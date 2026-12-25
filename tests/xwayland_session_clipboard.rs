// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Cross-subsystem regression for the Cutefish XWayland session-unlock fix:
// real Seat, SessionController, teardown, XFixes bridges, libxcb and epoll;
// only the X server and presentation of the lock screen are fixtures.
#[path = "support/xwm_wire.rs"]
mod xwm_wire;
use lawn_compositor::{
    clipboard::{selection::create_selection_pipe, stored_source::StoredSource},
    compositor::fence_watch::SurfaceDispatcher,
    core::main_loop::MainLoop,
    input::seat::Seat,
    scene::scene::Scene,
    session::{
        session_controller::SessionController, session_state::SessionState,
        session_teardown::SessionTeardown,
    },
    wm::window_manager::WindowManager,
    xwayland::{
        native_selection::SelectionBridge,
        selection_bridge::{ATOM_NAMES, Atoms, Kind},
        xwm_loop::XwmLoop,
        xwm_replies::NativeConnection,
    },
};
use std::{
    collections::BTreeMap,
    io::{Read, Write},
    net::Shutdown,
    os::unix::net::UnixStream,
    rc::Rc,
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};
use x11rb::{
    connection::Connection,
    protocol::{xfixes, xproto::*},
    x11_utils::Serialize,
};
const CLIP: u32 = 101;
const PRIMARY: u32 = 1;
const NATIVE: u32 = 205;
const SAVED: &[u8] = b"application/native-saved";
const BYTES: &[u8] = b"saved\0clipboard bytes";
fn name(atom: u32) -> &'static [u8] {
    match atom {
        201 => b"application/clipboard-old",
        202 => b"application/primary-old",
        203 => b"application/clipboard-new",
        204 => b"application/primary-new",
        NATIVE => SAVED,
        _ => panic!("unexpected fixture target {atom}"),
    }
}
fn target(owner: u32) -> u32 {
    match owner {
        410 => 201,
        420 => 202,
        411 => 203,
        421 => 204,
        _ => panic!("unknown X owner {owner}"),
    }
}
fn w(b: &[u8], i: usize) -> u32 {
    u32::from_ne_bytes(b[i..i + 4].try_into().unwrap())
}
fn s(b: &[u8], i: usize) -> u16 {
    u16::from_ne_bytes(b[i..i + 2].try_into().unwrap())
}
#[derive(Debug, Default)]
struct State {
    sequence: u16,
    windows: BTreeMap<u32, u32>,
    owners: BTreeMap<u32, u32>,
    queries: Vec<(u32, u32)>,
    discoveries: Vec<(u32, u32, u32)>,
    held: Option<SelectionNotifyEvent>,
    destroyed: Vec<u32>,
    claims: Vec<(u32, u32)>,
    exported: Vec<u8>,
    delivered: bool,
    defer_owner_loss: bool,
    pending_owner_loss: bool,
}
#[derive(Clone)]
struct X {
    writer: Arc<Mutex<UnixStream>>,
    state: Arc<Mutex<State>>,
}
impl X {
    fn inspect<T>(&self, f: impl FnOnce(&mut State) -> T) -> T {
        f(&mut self.state.lock().unwrap())
    }
    fn send(&self, b: impl AsRef<[u8]>) {
        let mut b = b.as_ref().to_vec();
        b.resize(b.len().max(32).next_multiple_of(4), 0);
        self.writer.lock().unwrap().write_all(&b).unwrap();
    }
    fn announce(&self, selection: u32, owner: u32, time: u32) {
        let (sequence, window) = self.inspect(|s| {
            s.owners.insert(selection, owner);
            (s.sequence, s.windows[&selection])
        });
        self.send(
            xfixes::SelectionNotifyEvent {
                response_type: 84,
                subtype: xfixes::SelectionEvent::SET_SELECTION_OWNER,
                sequence,
                window,
                owner,
                selection,
                timestamp: time,
                selection_timestamp: time,
            }
            .serialize(),
        );
    }
    fn run(&self, mut peer: UnixStream, a: Atoms) {
        xwm_wire::begin(&mut peer);
        let mut props = BTreeMap::new();
        loop {
            let mut h = [0; 4];
            if let Err(e) = peer.read_exact(&mut h) {
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::UnexpectedEof | std::io::ErrorKind::ConnectionReset
                ) {
                    return;
                }
                panic!("{e}")
            }
            let seq = self.inspect(|s| {
                s.sequence = s.sequence.wrapping_add(1);
                s.sequence
            });
            let mut r = vec![0; s(&h, 2) as usize * 4];
            r[..4].copy_from_slice(&h);
            peer.read_exact(&mut r[4..]).unwrap();
            match h[0] {
                QUERY_EXTENSION_REQUEST => {
                    let yes = &r[8..8 + s(&r, 4) as usize] == b"XFIXES";
                    self.send(
                        QueryExtensionReply {
                            sequence: seq,
                            length: 0,
                            present: yes,
                            major_opcode: if yes { 150 } else { 0 },
                            first_event: if yes { 84 } else { 0 },
                            first_error: 0,
                        }
                        .serialize(),
                    );
                }
                INTERN_ATOM_REQUEST => {
                    let n = &r[8..8 + s(&r, 4) as usize];
                    let atom = if n == SAVED {
                        if self.inspect(|s| std::mem::take(&mut s.pending_owner_loss)) {
                            self.announce(PRIMARY, 0, 601);
                        }
                        NATIVE
                    } else {
                        101 + ATOM_NAMES.iter().position(|x| *x == n).unwrap_or_else(|| {
                            panic!("stale proxy re-export: {}", String::from_utf8_lossy(n))
                        }) as u32
                    };
                    self.send(
                        InternAtomReply {
                            sequence: seq,
                            length: 0,
                            atom,
                        }
                        .serialize(),
                    );
                }
                GET_INPUT_FOCUS_REQUEST => self.send(
                    GetInputFocusReply {
                        sequence: seq,
                        length: 0,
                        revert_to: InputFocus::NONE,
                        focus: 1,
                    }
                    .serialize(),
                ),
                CREATE_WINDOW_REQUEST => {}
                150 => {
                    assert_eq!(h[1], 2);
                    self.inspect(|s| s.windows.insert(w(&r, 8), w(&r, 4)));
                }
                GET_SELECTION_OWNER_REQUEST => {
                    let sel = w(&r, 4);
                    let (owner, initial) = self.inspect(|s| {
                        let o = s.owners[&sel];
                        let initial = !s.queries.iter().any(|(a, _)| *a == sel);
                        s.queries.push((sel, o));
                        (o, initial)
                    });
                    self.send(
                        GetSelectionOwnerReply {
                            sequence: seq,
                            length: 0,
                            owner,
                        }
                        .serialize(),
                    );
                    if initial {
                        self.announce(sel, owner, 211);
                    }
                }
                SET_SELECTION_OWNER_REQUEST => {
                    let (owner, sel) = (w(&r, 4), w(&r, 8));
                    if sel != a.clipboard_manager {
                        self.inspect(|s| {
                            assert_eq!(
                                sel, PRIMARY,
                                "external CLIPBOARD ownership must never be overwritten"
                            );
                            if owner == 0 {
                                assert_eq!(
                                    s.owners[&sel], s.windows[&sel],
                                    "must not clear another X owner's selection"
                                );
                            } else {
                                assert_eq!(owner, s.windows[&sel]);
                            }
                            s.claims.push((sel, owner));
                        });
                    }
                    if owner == 0 && self.inspect(|s| s.defer_owner_loss) {
                        self.inspect(|s| {
                            s.owners.insert(sel, 0);
                            s.pending_owner_loss = true;
                        });
                    } else {
                        self.announce(sel, owner, if owner == 0 { 601 } else { 600 });
                    }
                }
                CONVERT_SELECTION_REQUEST => {
                    let (requestor, sel, t, prop, time) =
                        (w(&r, 4), w(&r, 8), w(&r, 12), w(&r, 16), w(&r, 20));
                    let msg = SelectionNotifyEvent {
                        response_type: SELECTION_NOTIFY_EVENT,
                        sequence: seq,
                        time,
                        requestor,
                        selection: sel,
                        target: t,
                        property: prop,
                    };
                    if t == a.targets {
                        let owner = self.inspect(|s| {
                            let o = s.owners[&sel];
                            s.discoveries.push((sel, o, time));
                            o
                        });
                        props.insert(requestor, target(owner));
                        self.send(msg.serialize());
                    } else {
                        assert_eq!((sel, t), (CLIP, 201));
                        self.inspect(|s| assert!(s.held.replace(msg).is_none()));
                    }
                }
                GET_PROPERTY_REQUEST => {
                    let atom = props[&w(&r, 4)];
                    self.send(
                        GetPropertyReply {
                            format: 32,
                            sequence: seq,
                            length: 1,
                            type_: AtomEnum::ATOM.into(),
                            bytes_after: 0,
                            value_len: 1,
                            value: atom.to_ne_bytes().into(),
                        }
                        .serialize(),
                    );
                }
                GET_ATOM_NAME_REQUEST => {
                    let n = name(w(&r, 4));
                    self.send(
                        GetAtomNameReply {
                            sequence: seq,
                            length: n.len().div_ceil(4) as u32,
                            name: n.to_vec(),
                        }
                        .serialize(),
                    );
                }
                DESTROY_WINDOW_REQUEST => self.inspect(|s| s.destroyed.push(w(&r, 4))),
                GET_WINDOW_ATTRIBUTES_REQUEST => {
                    assert_eq!(w(&r, 4), 779);
                    self.send(
                        GetWindowAttributesReply {
                            sequence: seq,
                            length: 3,
                            class: WindowClass::INPUT_OUTPUT,
                            your_event_mask: EventMask::NO_EVENT,
                            ..Default::default()
                        }
                        .serialize(),
                    );
                }
                CHANGE_WINDOW_ATTRIBUTES_REQUEST => assert_eq!(w(&r, 4), 779),
                CHANGE_PROPERTY_REQUEST => {
                    assert_eq!(
                        (w(&r, 4), w(&r, 8), w(&r, 12), r[16]),
                        (779, 700, NATIVE, 8)
                    );
                    let count = w(&r, 20) as usize;
                    self.inspect(|s| s.exported = r[24..24 + count].to_vec());
                }
                SEND_EVENT_REQUEST => {
                    assert_eq!(
                        (
                            w(&r, 4),
                            r[12] & 0x7f,
                            w(&r, 20),
                            w(&r, 24),
                            w(&r, 28),
                            w(&r, 32)
                        ),
                        (779, SELECTION_NOTIFY_EVENT, 779, PRIMARY, NATIVE, 700)
                    );
                    self.inspect(|s| s.delivered = true);
                }
                other => panic!("unexpected request {other}"),
            }
        }
    }
}

#[test]
fn lock_cancels_old_transfer_then_rediscovers_both_external_owners_and_reexports_only_native_saved_source()
 {
    exercise(false);
}

// Diagnostic regression: records an ordering limitation in pinned Cutefish,
// not a desired policy. Update the expectation if the reference is corrected.
#[test]
fn reference_delayed_own_owner_none_after_unlock_invalidates_pending_native_export() {
    exercise(true);
}

fn exercise(deferred: bool) {
    let main = MainLoop::new().unwrap();
    let ev = main.event_loop().clone();
    let scene = Scene::default();
    let dispatcher = SurfaceDispatcher::with_surface_container(ev.clone(), scene.root());
    let seat = Seat::new();
    let manager = WindowManager::new(dispatcher.clone(), ev.clone(), Some(seat.clone()));
    let teardown = SessionTeardown::new(dispatcher, &seat, &manager, None);
    // Synthetic presentation; actual session transitions, gates and teardown.
    let session = SessionController::new(None, Some(teardown), SessionState::Active);
    seat.set_session_gate(Some(session.clone()));
    manager.set_session_gate(Some(session.clone()));
    let clip = seat.selection();
    let pri = seat.primary_selection();
    let (app, peer) = UnixStream::pair().unwrap();
    let x = X {
        writer: Arc::new(Mutex::new(peer.try_clone().unwrap())),
        state: Default::default(),
    };
    x.inspect(|s| s.owners.extend([(CLIP, 410), (PRIMARY, 420)]));
    let worker = x.clone();
    let t = thread::spawn(move || {
        worker.run(
            peer,
            Atoms::from_replies([101, 102, 103, 104, 105, 106, 107, 108, 109, 110]),
        )
    });
    let pump = Rc::new(NativeConnection::connect(app).unwrap().into_pump());
    let c = SelectionBridge::new(pump.clone(), ev.clone(), 1, Kind::Clipboard, &clip);
    let p = SelectionBridge::new(pump.clone(), ev.clone(), 1, Kind::Primary, &pri);
    let (cr, pr) = (c.clone(), p.clone());
    let driver = XwmLoop::attach(
        pump.clone(),
        ev.clone(),
        move |e| {
            if !pr.event(e)? {
                cr.event(e)?;
            }
            Ok(())
        },
        || {},
        |e| panic!("private wire error: {e}"),
    )
    .unwrap();
    c.start().unwrap();
    p.start().unwrap();
    let until = |site: u32, condition: &dyn Fn() -> bool| {
        let end = Instant::now() + Duration::from_secs(5);
        while !condition() {
            ev.dispatch().unwrap();
            pump.connection().flush().unwrap();
            assert!(
                Instant::now() < end,
                "fixture timeout at line {site}: {:?}",
                x.state.lock().unwrap()
            );
            thread::yield_now();
        }
    };
    until(line!(), &|| {
        clip.source().is_some() && pri.source().is_some()
    });
    let old_c = clip.source().unwrap();
    let old_p = pri.source().unwrap();
    assert!(old_c.supports(name(201)) && old_p.supports(name(202)));
    let (rd, wr) = create_selection_pipe().unwrap();
    old_c.send(name(201), wr);
    until(line!(), &|| x.inspect(|s| s.held.is_some()));
    let late = x.inspect(|s| s.held.unwrap());
    assert!(session.request_lock());
    assert_eq!(session.state(), SessionState::Locking);
    assert!(
        clip.is_isolated()
            && pri.is_isolated()
            && clip.source().is_none()
            && pri.source().is_none()
    );
    session.notify_frame_presented();
    assert_eq!(session.state(), SessionState::Locked);
    until(line!(), &|| {
        x.inspect(|s| s.destroyed.contains(&late.requestor) && s.queries.len() == 4)
            && pump.pending() == 0
    });
    assert_eq!(
        rustix::io::read(&rd, &mut [0u8; 8]).unwrap(),
        0,
        "pending X conversion must close the real fd on isolation"
    );
    // Old owner finally responds after its requestor and writer were retired.
    // X event sequence denotes the latest processed request on this connection,
    // not the earlier ConvertSelection sequence.
    let mut late = late;
    late.sequence = x.inspect(|s| s.sequence);
    x.send(late.serialize());
    x.announce(CLIP, 411, 225);
    x.announce(PRIMARY, 421, 226);
    until(line!(), &|| c.timestamp() == 225 && p.timestamp() == 226);
    assert!(clip.source().is_none() && pri.source().is_none());
    assert!(session.request_unlock());
    assert_eq!(session.state(), SessionState::Unlocking);
    assert!(clip.is_isolated() && pri.is_isolated());
    session.notify_frame_presented();
    assert_eq!(session.state(), SessionState::Active);
    assert!(
        clip.source().is_none() && pri.source().is_none(),
        "stale imported sources are not republished as local sources"
    );
    until(line!(), &|| {
        clip.source().is_some() && pri.source().is_some()
    });
    let new_c = clip.source().unwrap();
    let new_p = pri.source().unwrap();
    assert!(!Rc::ptr_eq(&new_c, &old_c) && new_c.supports(name(203)) && !new_c.supports(name(201)));
    assert!(!Rc::ptr_eq(&new_p, &old_p) && new_p.supports(name(204)) && !new_p.supports(name(202)));
    x.inspect(|s| {
        assert!(s.claims.is_empty());
        for (sel, old, new) in [(CLIP, 410, 411), (PRIMARY, 420, 421)] {
            assert_eq!(
                s.queries
                    .iter()
                    .filter(|(a, _)| *a == sel)
                    .map(|(_, o)| *o)
                    .collect::<Vec<_>>(),
                [old, old, new]
            );
            assert!(s.discoveries.contains(&(sel, new, x11rb::CURRENT_TIME)));
        }
    });
    // On the same Seat, a real saved native source must be exported again.
    x.inspect(|s| s.defer_owner_loss = deferred);
    let saved = StoredSource::new();
    saved
        .payloads
        .borrow_mut()
        .insert(SAVED.to_vec(), Rc::from(BYTES));
    let local = saved.data_source();
    local.offer(SAVED);
    assert!(pri.set_source(Some(local.clone())));
    until(line!(), &|| {
        p.timestamp() == 600 && x.inspect(|s| s.claims.len() == 1)
    });
    assert!(session.request_lock());
    session.notify_frame_presented();
    until(line!(), &|| {
        (if deferred {
            x.inspect(|s| s.pending_owner_loss)
        } else {
            p.timestamp() == 601
        }) && x.inspect(|s| s.owners[&PRIMARY] == 0)
            && pump.pending() == 0
    });
    assert!(session.request_unlock());
    session.notify_frame_presented();
    if deferred {
        // The old notification arrives immediately before the InternAtom
        // reply for the restored local source. The source's unconditional
        // ++m_generation on owner NONE invalidates the pending export.
        until(line!(), &|| {
            p.timestamp() == 601 && pump.pending() == 0 && clip.source().is_some()
        });
        assert!(Rc::ptr_eq(&pri.source().unwrap(), &local));
        x.inspect(|s| {
            assert_eq!(s.owners[&PRIMARY], 0);
            assert_eq!(s.claims, [(PRIMARY, s.windows[&PRIMARY]), (PRIMARY, 0)]);
        });
    } else {
        until(line!(), &|| {
            x.inspect(|s| s.claims.len() == 3) && clip.source().is_some()
        });
        assert!(Rc::ptr_eq(&pri.source().unwrap(), &local));
        let req = x.inspect(|s| {
            let own = s.windows[&PRIMARY];
            assert_eq!(s.claims, [(PRIMARY, own), (PRIMARY, 0), (PRIMARY, own)]);
            SelectionRequestEvent {
                response_type: SELECTION_REQUEST_EVENT,
                sequence: s.sequence,
                time: 601,
                owner: own,
                requestor: 779,
                selection: PRIMARY,
                target: NATIVE,
                property: 700,
            }
        });
        x.send(req.serialize());
        until(line!(), &|| x.inspect(|s| s.delivered));
        assert_eq!(x.inspect(|s| s.exported.clone()), BYTES);
    }
    drop(driver);
    drop(p);
    drop(c);
    drop(pump);
    x.writer.lock().unwrap().shutdown(Shutdown::Both).unwrap();
    t.join().unwrap();
}
