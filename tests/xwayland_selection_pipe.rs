// Copyright 2017 The ChromiumOS Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.sommelier file.

// Keep these nonblocking EOF tests in a harness that does not spawn child
// processes. CLOEXEC closes a writer at exec, not while the child is between
// fork and exec; another test in the same process could extend its lifetime.
use lawn_compositor::{
    clipboard::selection::{SelectionController, create_selection_pipe},
    xwayland::selection_bridge::{Atoms, ImportedSource, Incoming, ReadAction, Receive},
};
use std::{cell::RefCell, collections::BTreeMap, fs::File, io::Read, rc::Rc};
use x11rb::protocol::xproto::{Atom, AtomEnum, GetAtomNameReply, GetPropertyReply};

const IDS: [u32; 10] = [101, 102, 103, 104, 105, 106, 107, 108, 109, 110];
fn prop(ty: Atom, format: u8, after: u32, data: &[u8]) -> GetPropertyReply {
    GetPropertyReply {
        type_: ty,
        format,
        sequence: 1,
        length: data.len().div_ceil(4) as u32,
        bytes_after: after,
        value_len: (data.len() * 8 / format as usize) as u32,
        value: data.into(),
    }
}
fn name(s: &[u8]) -> GetAtomNameReply {
    GetAtomNameReply {
        sequence: 1,
        length: s.len().div_ceil(4) as u32,
        name: s.into(),
    }
}
#[test]
fn prefers_utf8_over_dead_mime_atoms_in_either_reply_order() {
    let a = Atoms::from_replies(IDS);
    for first in [true, false] {
        let got = Rc::new(RefCell::new(Vec::new()));
        let recorded = got.clone();
        let receive: Rc<Receive> = Rc::new(move |atom, fd, g| {
            assert_eq!(g, 33);
            recorded.borrow_mut().push(atom);
            // Fixture owner advertises MIME spellings but only converts UTF8_STRING.
            if atom == a.utf8 {
                assert_eq!(rustix::io::write(&fd, b"actual X payload").unwrap(), 16);
            }
        });
        let s = ImportedSource::new(&receive, 33);
        if first {
            s.atom_named(a, a.utf8, &name(b"UTF8_STRING"));
        }
        s.atom_named(a, 150, &name(b"text/plain;charset=utf-8"));
        s.atom_named(a, 151, &name(b"text/plain;charset=UTF-8"));
        s.atom_named(a, a.text, &name(b"TEXT"));
        s.atom_named(a, 152, &name(b"text/plain"));
        s.atom_named(a, 153, &name(b"SAVE_TARGETS"));
        if !first {
            s.atom_named(a, a.utf8, &name(b"UTF8_STRING"));
        }
        assert!(!s.source.supports(b"SAVE_TARGETS"));
        let controller = SelectionController::new();
        controller.set_source(Some(s.source.clone()));
        let source = controller.source().unwrap();
        for mime in [
            b"text/plain".as_slice(),
            b"text/plain;charset=utf-8",
            b"text/plain;charset=UTF-8",
        ] {
            let (rd, wr) = create_selection_pipe().unwrap();
            source.send(mime, wr);
            let mut data = vec![];
            File::from(rd).read_to_end(&mut data).unwrap();
            assert_eq!(data, b"actual X payload");
        }
        assert_eq!(&*got.borrow(), &[a.utf8; 3]);
        let mut export = BTreeMap::new();
        a.export_text_aliases(&source, &mut export);
        assert_eq!(&export[&a.text], b"text/plain;charset=utf-8");
        source.invalidate();
        let (rd, wr) = create_selection_pipe().unwrap();
        source.send(b"text/plain", wr);
        assert_eq!(rustix::io::read(rd, &mut [0; 1]).unwrap(), 0);
        assert_eq!(got.borrow().len(), 3);
    }
}
#[test]
fn targets_filters_protocol_types_and_rejects_truncation() {
    let a = Atoms::from_replies(IDS);
    let data = [a.targets, a.timestamp, a.incr, 420, a.utf8]
        .into_iter()
        .flat_map(u32::to_ne_bytes)
        .collect::<Vec<_>>();
    let good = prop(AtomEnum::ATOM.into(), 32, 0, &data);
    assert_eq!(a.imported_targets(&good), Some(vec![420, a.utf8]));
    assert!(
        a.imported_targets(&prop(AtomEnum::ATOM.into(), 32, 4, &data))
            .is_none()
    );
    assert!(
        a.imported_targets(&prop(AtomEnum::ATOM.into(), 8, 0, &data))
            .is_none()
    );
    assert!(
        a.imported_targets(&prop(AtomEnum::ATOM.into(), 32, 0, &vec![0; 129 * 4]))
            .is_none()
    );
}
#[test]
fn incremental_latin1_offsets_and_terminator_use_original_property_bytes() {
    let a = Atoms::from_replies(IDS);
    let (rd, wr) = create_selection_pipe().unwrap();
    let mut t = Incoming::new(wr, a.text).unwrap();
    assert_eq!(
        t.read_property(a, Some(&prop(a.incr, 32, 0, &28u32.to_ne_bytes()))),
        ReadAction::DeleteProperty
    );
    assert_eq!(
        t.read_property(a, Some(&prop(AtomEnum::STRING.into(), 8, 2, &[0xbc; 4]))),
        ReadAction::ReadProperty { offset: 1 }
    );
    assert_eq!(
        t.read_property(a, Some(&prop(AtomEnum::STRING.into(), 8, 0, b"ok"))),
        ReadAction::DeleteProperty
    );
    assert_eq!(
        t.read_property(a, Some(&prop(AtomEnum::STRING.into(), 8, 0, b""))),
        ReadAction::Finish(true)
    );
    drop(t);
    let mut bytes = String::new();
    File::from(rd).read_to_string(&mut bytes).unwrap();
    assert_eq!(bytes, "¼¼¼¼ok");
}
#[test]
fn regular_transfer_resumes_after_pipe_backpressure() {
    let a = Atoms::from_replies(IDS);
    let (rd, wr) = create_selection_pipe().unwrap();
    let capacity = rustix::pipe::fcntl_getpipe_size(&wr).unwrap();
    let payload = (0..capacity + 8192)
        .map(|n| (n % 251) as u8)
        .collect::<Vec<_>>();
    let mut t = Incoming::new(wr, a.utf8).unwrap();
    let mut action = t.read_property(a, Some(&prop(a.utf8, 8, 0, &payload)));
    assert_eq!(action, ReadAction::WaitWritable);
    let mut all = vec![];
    let mut buf = vec![0; capacity];
    while action == ReadAction::WaitWritable {
        let n = rustix::io::read(&rd, &mut buf[..]).unwrap();
        all.extend_from_slice(&buf[..n]);
        action = t.write_pipe();
    }
    assert_eq!(action, ReadAction::Finish(true));
    drop(t);
    File::from(rd).read_to_end(&mut all).unwrap();
    assert_eq!(all, payload);
}

#[test]
fn drained_pipe_reaches_eof_only_after_the_last_writer_closes() {
    let a = Atoms::from_replies(IDS);
    let (rd, wr) = create_selection_pipe().unwrap();
    let extra_writer = wr.try_clone().unwrap();
    let mut transfer = Incoming::new(wr, a.utf8).unwrap();
    assert_eq!(
        transfer.read_property(a, Some(&prop(a.utf8, 8, 0, b"x"))),
        ReadAction::Finish(true)
    );
    drop(transfer);

    let mut byte = [0; 1];
    assert_eq!(rustix::io::read(&rd, &mut byte), Ok(1));
    assert_eq!(&byte, b"x");
    assert_eq!(
        rustix::io::read(&rd, &mut byte),
        Err(rustix::io::Errno::AGAIN)
    );
    drop(extra_writer);
    assert_eq!(rustix::io::read(&rd, &mut byte), Ok(0));
}
