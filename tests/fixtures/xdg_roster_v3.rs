// Real native wire regressions for the one-shot Dock observation. These
// exercise existing WM/foreign-list/task owners, not an alternate roster model.
use super::*;

// A successful roster must be one entire response with a strictly increasing
// receipt, not a partial row stream. A failure has no begin or rows.
fn consume_roster(
    c: &mut Client,
    cookie: u32,
    prior_revision: &mut u64,
) -> Result<Vec<RosterRow>, task_manager::RosterStatus> {
    let end = c
        .state
        .roster_observations
        .iter()
        .position(|event| matches!(event, RosterObservation::Done { .. }))
        .expect("one-shot roster done");
    let events: Vec<_> = c.state.roster_observations.drain(..=end).collect();
    let (last, preceding) = events.split_last().unwrap();
    let RosterObservation::Done {
        cookie: done_cookie,
        revision,
        status,
    } = *last
    else {
        unreachable!()
    };
    assert_eq!(done_cookie, cookie);
    if status != task_manager::RosterStatus::Complete {
        assert_eq!(revision, 0);
        assert!(
            preceding.is_empty(),
            "failure must contain no rows: {events:?}"
        );
        return Err(status);
    }
    let (begin, rows) = preceding.split_first().expect("complete roster begin");
    assert_eq!(
        *begin,
        RosterObservation::Begin {
            cookie,
            revision,
            count: rows.len().try_into().unwrap(),
        }
    );
    assert!(revision > *prior_revision);
    *prior_revision = revision;
    Ok(rows
        .iter()
        .map(|event| match event {
            RosterObservation::Row(row) if row.cookie == cookie => row.clone(),
            _ => panic!("not a row in this response: {event:?}"),
        })
        .collect())
}

#[derive(Default)]
struct RosterRequests {
    cookie: u32,
    revision: u64,
}
impl RosterRequests {
    fn issue(
        &mut self,
        manager: &task_manager::LawnToplevelTaskManagerV1,
        list: &toplevel_list::ExtForeignToplevelListV1,
    ) -> u32 {
        self.cookie += 1;
        manager.snapshot_roster(list, self.cookie);
        self.cookie
    }
    fn consume(
        &mut self,
        c: &mut Client,
        cookie: u32,
    ) -> Result<Vec<RosterRow>, task_manager::RosterStatus> {
        consume_roster(c, cookie, &mut self.revision)
    }
    fn request(
        &mut self,
        c: &mut Client,
        manager: &task_manager::LawnToplevelTaskManagerV1,
        list: &toplevel_list::ExtForeignToplevelListV1,
    ) -> Result<Vec<RosterRow>, task_manager::RosterStatus> {
        assert!(
            c.state.roster_observations.is_empty(),
            "unsolicited roster event"
        );
        let cookie = self.issue(manager, list);
        c.sync();
        let response = self.consume(c, cookie);
        assert!(c.state.roster_observations.is_empty(), "extra roster event");
        response
    }
}

#[test]
fn native_dock_v3_roster_uses_current_extensions_and_exact_list() {
    use lawn_compositor::{
        compositor::{output::OutputView, output_scale::OutputScale},
        session::{session_controller::SessionController, session_state::SessionState},
        wayland::protocols::foreign_toplevel_list::create_foreign_toplevel_list_with_tasks,
        wm::desks::DesksCreationRemovalSource,
    };
    use std::sync::{Arc, Mutex};
    use task_manager::RosterStatus::{Incomplete, Retired};
    const APP: &str = "org.example.Roster";
    const A: &str = "Initial roster A";
    const B: &str = "Late roster B";
    const A_RENAMED: &str = "Current roster A";
    const APP_RENAMED: &str = "org.example.Current";
    const OUTPUT: &str = "roster-wire-output";
    const OUTPUT_RENAMED: &str = "roster-wire-output-current";
    const LONG_LEN: usize = 2100;

    let f = Fixture::with_scene(true);
    f.dispatcher
        .mutate(|t| {
            t.set_output_views(vec![OutputView {
                id: "roster-logical-id".into(),
                wayland_name: OUTPUT.into(),
                bounds: Rect::new(0, 0, 1280, 800),
                scale: OutputScale::from_numerator(120).unwrap(),
            }]);
        })
        .unwrap();
    let (app_tx, app_rx) = mpsc::channel();
    let (app_go, app_wait) = mpsc::channel();
    let (boundary_tx, boundary_rx) = mpsc::channel::<usize>();
    let app_peer = f.peer();
    let app = thread::spawn(move || {
        let mut c = Client::new(app_peer);
        let a = c.map(300, 200);
        a.t.set_title(A.into());
        a.t.set_app_id(APP.into());
        c.checkpoint(&app_tx, &app_wait);
        let b = c.map(200, 150);
        b.t.set_title(B.into());
        b.t.set_app_id(APP.into());
        c.checkpoint(&app_tx, &app_wait);
        let boundary_title_len = boundary_rx.recv().unwrap();
        a.t.set_title("b".repeat(boundary_title_len));
        c.checkpoint(&app_tx, &app_wait);
        a.t.set_title("b".repeat(boundary_title_len + 1));
        c.checkpoint(&app_tx, &app_wait);
        // Each ordinary Wayland string message fits the wire individually,
        // but two such strings exceed the deliberate 4096-byte roster bound.
        a.t.set_title("t".repeat(LONG_LEN));
        a.t.set_app_id("a".repeat(LONG_LEN));
        c.checkpoint(&app_tx, &app_wait);
        a.t.set_title(A_RENAMED.into());
        a.t.set_app_id(APP_RENAMED.into());
        c.checkpoint(&app_tx, &app_wait);
        b.t.destroy();
        b.x.destroy();
        b.surface.destroy();
        c.checkpoint(&app_tx, &app_wait);
        a.t.destroy();
        a.x.destroy();
        a.surface.destroy();
        c.checkpoint(&app_tx, &app_wait);
    });
    f.recv(&app_rx);
    let a = f.only();
    let desks = f.manager.desks();
    let active_desk = desks.desk_of(&a).unwrap().id();
    let first = desks
        .new_desk(DesksCreationRemovalSource::Api, "other")
        .unwrap();
    let second = desks
        .new_desk(DesksCreationRemovalSource::Api, "another")
        .unwrap();
    let (first_desk, second_desk) = (first.id(), second.id());
    assert_ne!(first_desk, second_desk);

    // Use the existing read-authorized fixture; no task-action requests,
    // role changes, input or authorization changes to production.
    let (s, peer) = UnixStream::pair().unwrap();
    let native = f.server.insert_client(s).unwrap();
    let granted = Arc::new(Mutex::new(native.id()));
    let (_, reg) = create_foreign_toplevel_list_with_tasks(
        &f.server,
        &f.manager,
        Arc::new(|_| false),
        Some(Arc::new(move |c| *granted.lock().unwrap() == c.id())),
    )
    .unwrap();
    let session = SessionController::new(None, None, SessionState::Active);
    session.set_seat_active(true);
    reg.observe_session(session.clone());

    fn listed_handle(
        c: &Client,
        list: &toplevel_list::ExtForeignToplevelListV1,
        title: &str,
    ) -> toplevel_handle::ExtForeignToplevelHandleV1 {
        let matching: Vec<_> = c
            .state
            .foreign_handles
            .iter()
            .filter(|h| {
                h.is_alive()
                    && c.state
                        .foreign_list_announcements
                        .contains(&(list.id(), h.id()))
                    && c.state.events.iter().any(|e| {
                        matches!(e, Event::ForeignTitle(id, name)
                            if *id == h.id().protocol_id() && name == title)
                    })
            })
            .collect();
        assert_eq!(matching.len(), 1);
        (*matching[0]).clone()
    }
    fn verify_row(
        c: &Client,
        rows: &[RosterRow],
        handle: &toplevel_handle::ExtForeignToplevelHandleV1,
        extension: &task::LawnToplevelTaskV1,
        title: &str,
        app_id: &str,
        desk: u32,
    ) -> u32 {
        let matches: Vec<_> = rows
            .iter()
            .filter(|row| row.toplevel == handle.id())
            .collect();
        assert_eq!(matches.len(), 1);
        let row = matches[0];
        assert_eq!(row.task, extension.id());
        let identifier = c
            .state
            .events
            .iter()
            .find_map(|event| match event {
                Event::ForeignIdentifier(id, value) if *id == handle.id().protocol_id() => {
                    Some(value)
                }
                _ => None,
            })
            .unwrap();
        assert!(!identifier.is_empty());
        assert_eq!(&row.identifier, identifier);
        assert_eq!((row.title.as_str(), row.app_id.as_str()), (title, app_id));
        assert_eq!(row.desk, desk);
        assert!(!row.output.is_empty());
        assert!(
            row.installed_app_id.is_empty(),
            "declared app ID is not installed identity proof"
        );
        let (live_flags, live_desk, live_output) = c
            .state
            .task_observations
            .iter()
            .rev()
            .find_map(|event| match event {
                TaskObservation::State {
                    id,
                    flags,
                    desk,
                    output,
                } if *id == extension.id().protocol_id() => Some((*flags, *desk, output)),
                _ => None,
            })
            .expect("already armed current task state");
        assert_eq!(
            (row.flags, row.desk, &row.output),
            (live_flags, live_desk, live_output)
        );
        row.flags
    }
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let observer = thread::spawn(move || {
        let mut c = Client::new(peer);
        let manager: task_manager::LawnToplevelTaskManagerV1 =
            c.globals.bind(&c.q.handle(), 3..=3, ()).unwrap();
        let l1: toplevel_list::ExtForeignToplevelListV1 =
            c.globals.bind(&c.q.handle(), 1..=1, ()).unwrap();
        let l2: toplevel_list::ExtForeignToplevelListV1 =
            c.globals.bind(&c.q.handle(), 1..=1, ()).unwrap();
        c.sync();
        assert_eq!(manager.version(), 3);
        assert!(c.state.events.contains(&Event::TaskAvailable(1)));
        assert!(
            c.state.roster_observations.is_empty(),
            "v3 binds are non-opted-in"
        );
        assert_eq!(c.state.foreign_handles.len(), 2);
        let a1 = listed_handle(&c, &l1, A);
        let a2 = listed_handle(&c, &l2, A);
        assert_ne!(a1.id(), a2.id());
        let mut requests = RosterRequests::default();
        // One current extension per row; ordinary use of a v3 manager and
        // child must not start a roster stream.
        let ta1 = manager.get_task(&a1, &c.q.handle(), ());
        assert_eq!(
            ta1.version(),
            3,
            "scanner negotiates the child at the manager version"
        );
        c.sync();
        assert!(
            c.state.roster_observations.is_empty(),
            "v3 ordinary task is non-opted-in"
        );
        let rows = requests.request(&mut c, &manager, &l1).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].output, OUTPUT);
        verify_row(&c, &rows, &a1, &ta1, A, APP, active_desk);
        assert_eq!(requests.request(&mut c, &manager, &l2), Err(Incomplete));
        // A task belongs to its existing compositor owner and exact foreign
        // handle, not to the manager resource that constructed it. Version 3
        // must observe an already-armed v2 extension without replacing it.
        let legacy_manager: task_manager::LawnToplevelTaskManagerV1 =
            c.globals.bind(&c.q.handle(), 2..=2, ()).unwrap();
        let ta2 = legacy_manager.get_task(&a2, &c.q.handle(), ());
        assert_eq!(legacy_manager.version(), 2);
        assert_eq!(ta2.version(), 2);
        legacy_manager.destroy();
        c.sync();
        assert!(ta2.is_alive());
        assert!(
            !c.state
                .events
                .contains(&Event::TaskClosed(ta2.id().protocol_id()))
        );
        let rows = requests.request(&mut c, &manager, &l2).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].output, OUTPUT);
        verify_row(&c, &rows, &a2, &ta2, A, APP, active_desk);

        c.checkpoint(&tx, &permit); // Map B after the first complete observation.
        c.sync();
        assert_eq!(c.state.foreign_handles.len(), 4);
        let b1 = listed_handle(&c, &l1, B);
        let b2 = listed_handle(&c, &l2, B);
        assert_ne!(b1.id(), b2.id());
        assert_ne!(b1.id(), a1.id());
        assert_eq!(requests.request(&mut c, &manager, &l1), Err(Incomplete));
        assert_eq!(requests.request(&mut c, &manager, &l2), Err(Incomplete));

        c.checkpoint(&tx, &permit); // WM minimizes/moves B before its task extension.
        c.sync();
        assert_eq!(requests.request(&mut c, &manager, &l1), Err(Incomplete));
        let tb1 = manager.get_task(&b1, &c.q.handle(), ());
        let rows = requests.request(&mut c, &manager, &l1).unwrap();
        assert_eq!(rows.len(), 2);
        verify_row(&c, &rows, &a1, &ta1, A, APP, active_desk);
        assert_eq!(
            verify_row(&c, &rows, &b1, &tb1, B, APP, first_desk) & (2 | 8),
            2 | 8
        );
        assert_ne!(rows[0].identifier, rows[1].identifier);
        assert_eq!(requests.request(&mut c, &manager, &l2), Err(Incomplete));
        let tb2 = manager.get_task(&b2, &c.q.handle(), ());
        let rows = requests.request(&mut c, &manager, &l2).unwrap();
        assert_eq!(rows.len(), 2);
        verify_row(&c, &rows, &a2, &ta2, A, APP, active_desk);
        assert_eq!(
            verify_row(&c, &rows, &b2, &tb2, B, APP, first_desk) & (2 | 8),
            2 | 8
        );

        assert!(rows.iter().all(|row| row.output == OUTPUT));

        let before = c.state.task_observations.len();
        c.checkpoint(&tx, &permit); // Existing output-view observer refreshes wire names.
        c.sync();
        for extension in [&ta1, &ta2, &tb1, &tb2] {
            let tid = extension.id().protocol_id();
            assert!(
                c.state.task_observations[before..]
                    .windows(2)
                    .any(|pair| matches!(pair,
                        [TaskObservation::State { id, output, .. }, TaskObservation::Done(done)]
                        if *id == tid && *done == tid && output == OUTPUT_RENAMED
                    ))
            );
        }
        for list in [&l1, &l2] {
            let rows = requests.request(&mut c, &manager, list).unwrap();
            assert_eq!(rows.len(), 2);
            assert!(rows.iter().all(|row| row.output == OUTPUT_RENAMED));
        }

        let before = c.state.task_observations.len();
        c.checkpoint(&tx, &permit); // Existing active extensions are refresh triggers.
        c.sync();
        for extension in [&tb1, &tb2] {
            let tid = extension.id().protocol_id();
            assert!(c.state.task_observations[before..].windows(2).any(|pair| matches!(pair,
                [TaskObservation::State { id, flags, desk, .. }, TaskObservation::Done(done)]
                if *id == tid && *done == tid && *desk == second_desk && *flags & (2 | 8) == 2 | 8
            )));
        }
        let rows = requests.request(&mut c, &manager, &l1).unwrap();
        assert_eq!(rows.len(), 2);
        verify_row(&c, &rows, &b1, &tb1, B, APP, second_desk);

        // These four requests are ordered on the same native connection.
        // The first snapshot sees the lost task, the second its replacement.
        let old_task_id = tb1.id();
        tb1.destroy();
        let missing_cookie = requests.issue(&manager, &l1);
        let tb1 = manager.get_task(&b1, &c.q.handle(), ());
        assert_ne!(tb1.id(), old_task_id);
        let replacement_cookie = requests.issue(&manager, &l1);
        c.sync();
        assert_eq!(requests.consume(&mut c, missing_cookie), Err(Incomplete));
        let rows = requests.consume(&mut c, replacement_cookie).unwrap();
        assert_eq!(rows.len(), 2);
        verify_row(&c, &rows, &b1, &tb1, B, APP, second_desk);
        assert!(c.state.roster_observations.is_empty());
        let duplicate = manager.get_task(&b1, &c.q.handle(), ());
        assert_eq!(requests.request(&mut c, &manager, &l1), Err(Incomplete));
        assert_eq!(requests.request(&mut c, &manager, &l2).unwrap().len(), 2);
        duplicate.destroy();
        let rows = requests.request(&mut c, &manager, &l1).unwrap();
        assert_eq!(rows.len(), 2);

        // Derive the literal wire boundary from the actual observed other
        // fields, independently of the production size helper. A single
        // ASCII byte then crosses exactly one aligned word.
        let a_row = rows.iter().find(|row| row.toplevel == a1.id()).unwrap();
        let pad = |s: &str| (s.len() + 1).next_multiple_of(4);
        let fixed = 48
            + pad(&a_row.identifier)
            + pad(&a_row.app_id)
            + pad(&a_row.output)
            + pad(&a_row.installed_app_id);
        let boundary_title_len = 4096 - fixed - 1;
        assert!(boundary_title_len > 0);
        assert_eq!(fixed + (boundary_title_len + 1).next_multiple_of(4), 4096);
        assert_eq!(fixed + (boundary_title_len + 2).next_multiple_of(4), 4100);
        boundary_tx.send(boundary_title_len).unwrap();

        c.checkpoint(&tx, &permit); // Real 4096-byte row on pinned native wire.
        c.sync();
        let exact_title = "b".repeat(boundary_title_len);
        for (list, handle, extension) in [(&l1, &a1, &ta1), (&l2, &a2, &ta2)] {
            let rows = requests.request(&mut c, &manager, list).unwrap();
            assert_eq!(rows.len(), 2);
            verify_row(&c, &rows, handle, extension, &exact_title, APP, active_desk);
            let row = rows.iter().find(|row| row.toplevel == handle.id()).unwrap();
            assert_eq!(
                48 + pad(&row.identifier)
                    + pad(&row.title)
                    + pad(&row.app_id)
                    + pad(&row.output)
                    + pad(&row.installed_app_id),
                4096
            );
        }
        c.checkpoint(&tx, &permit); // 4100 bytes, legacy title still delivered.
        c.sync();
        let over_title = "b".repeat(boundary_title_len + 1);
        for handle in [&a1, &a2] {
            assert!(c.state.events.contains(&Event::ForeignTitle(
                handle.id().protocol_id(),
                over_title.clone()
            )));
        }
        assert_eq!(requests.request(&mut c, &manager, &l1), Err(Incomplete));
        assert_eq!(requests.request(&mut c, &manager, &l2), Err(Incomplete));

        c.checkpoint(&tx, &permit); // Oversized combined row, normal legacy fields.
        c.sync();
        for handle in [&a1, &a2] {
            let id = handle.id().protocol_id();
            assert!(
                c.state
                    .events
                    .contains(&Event::ForeignTitle(id, "t".repeat(LONG_LEN)))
            );
            assert!(
                c.state
                    .events
                    .contains(&Event::ForeignApp(id, "a".repeat(LONG_LEN)))
            );
        }
        assert_eq!(requests.request(&mut c, &manager, &l1), Err(Incomplete));
        assert_eq!(requests.request(&mut c, &manager, &l2), Err(Incomplete));

        c.checkpoint(&tx, &permit); // Valid-sized metadata recovers on same connection.
        c.sync();
        let rows = requests.request(&mut c, &manager, &l1).unwrap();
        assert_eq!(rows.len(), 2);
        verify_row(&c, &rows, &a1, &ta1, A_RENAMED, APP_RENAMED, active_desk);
        verify_row(&c, &rows, &b1, &tb1, B, APP, second_desk);
        // Explicit client destruction of the still-eligible foreign handle
        // loses exact coverage of l1, not l2's independently issued handle.
        tb1.destroy();
        b1.destroy();
        assert_eq!(requests.request(&mut c, &manager, &l1), Err(Incomplete));
        let rows = requests.request(&mut c, &manager, &l2).unwrap();
        assert_eq!(rows.len(), 2);
        verify_row(&c, &rows, &b2, &tb2, B, APP, second_desk);
        l1.stop();
        assert_eq!(requests.request(&mut c, &manager, &l1), Err(Retired));
        assert!(c.state.events.contains(&Event::ForeignFinished));
        assert!(
            !c.state
                .events
                .contains(&Event::TaskClosed(ta1.id().protocol_id())),
            "stopping enumeration does not close its existing task"
        );

        c.checkpoint(&tx, &permit); // Actual B removal.
        c.sync();
        assert!(
            c.state
                .events
                .contains(&Event::TaskClosed(tb2.id().protocol_id()))
        );
        assert!(
            c.state
                .events
                .contains(&Event::ForeignClosed(b2.id().protocol_id()))
        );
        let rows = requests.request(&mut c, &manager, &l2).unwrap();
        assert_eq!(rows.len(), 1);
        verify_row(&c, &rows, &a2, &ta2, A_RENAMED, APP_RENAMED, active_desk);

        c.checkpoint(&tx, &permit); // Actual A removal proves complete empty.
        c.sync();
        assert!(requests.request(&mut c, &manager, &l2).unwrap().is_empty());
        c.checkpoint(&tx, &permit); // Existing session revocation, not empty.
        c.sync();
        assert!(c.state.events.contains(&Event::TaskAvailable(0)));
        assert_eq!(requests.request(&mut c, &manager, &l2), Err(Retired));
        c.checkpoint(&tx, &permit); // Existing seat returns; old lists stay retired.
        c.sync();
        assert_eq!(
            c.state
                .events
                .iter()
                .rev()
                .find(|event| matches!(event, Event::TaskAvailable(_))),
            Some(&Event::TaskAvailable(1))
        );
        assert_eq!(requests.request(&mut c, &manager, &l1), Err(Retired));
        assert_eq!(requests.request(&mut c, &manager, &l2), Err(Retired));
        let l3: toplevel_list::ExtForeignToplevelListV1 =
            c.globals.bind(&c.q.handle(), 1..=1, ()).unwrap();
        c.sync();
        assert!(
            !c.state
                .foreign_list_announcements
                .iter()
                .any(|(list, _)| *list == l3.id())
        );
        assert!(requests.request(&mut c, &manager, &l3).unwrap().is_empty());

        ta1.destroy();
        ta2.destroy();
        tb2.destroy();
        a1.destroy();
        a2.destroy();
        b2.destroy();
        l1.destroy();
        l2.destroy();
        l3.destroy();
        manager.destroy();
        c.sync();
        assert!(c.state.roster_observations.is_empty());
        tx.send(()).unwrap();
    });
    f.recv(&rx);
    app_go.send(()).unwrap();
    f.recv(&app_rx);
    let b = f
        .manager
        .windows()
        .into_iter()
        .find(|w| w.title() == B)
        .unwrap();
    assert_eq!(f.manager.windows().len(), 2);
    assert_ne!(a.id(), b.id());
    assert_eq!(a.application_id(), b.application_id());
    go.send(()).unwrap();
    f.recv(&rx);
    f.dispatcher
        .mutate(|t| {
            // The WM's desk move deliberately restores minimized windows.
            // Move first, then minimize on the hidden destination.
            assert!(desks.move_window_from_active_desk_to(t, &b, &first));
            b.minimize(t);
        })
        .unwrap();
    assert_eq!(b.state_type(), WindowStateType::Minimized);
    assert_eq!(desks.desk_of(&b).unwrap().id(), first_desk);
    assert!(b.is_desk_hidden());
    go.send(()).unwrap();
    f.recv(&rx);
    f.dispatcher
        .mutate(|t| {
            let mut views = t.output_views().to_vec();
            assert_eq!(views.len(), 1);
            assert_eq!(views[0].wayland_name, OUTPUT);
            views[0].wayland_name = OUTPUT_RENAMED.into();
            assert!(t.set_output_views(views));
        })
        .unwrap();
    go.send(()).unwrap();
    f.recv(&rx);
    f.dispatcher
        .mutate(|t| {
            desks.send_to_desk_at_index(t, &b, desks.desk_index(&second));
            b.minimize(t);
        })
        .unwrap();
    assert_eq!(desks.desk_of(&b).unwrap().id(), second_desk);
    assert_eq!(b.state_type(), WindowStateType::Minimized);
    assert!(b.is_desk_hidden());
    go.send(()).unwrap();
    f.recv(&rx);
    app_go.send(()).unwrap();
    f.recv(&app_rx);
    let boundary_title_len = a.title().len();
    assert!(boundary_title_len > 0 && boundary_title_len < 4096);
    assert_eq!(a.title(), "b".repeat(boundary_title_len));
    go.send(()).unwrap();
    f.recv(&rx);
    app_go.send(()).unwrap();
    f.recv(&app_rx);
    assert_eq!(a.title(), "b".repeat(boundary_title_len + 1));
    go.send(()).unwrap();
    f.recv(&rx);
    app_go.send(()).unwrap();
    f.recv(&app_rx);
    assert_eq!(a.title(), "t".repeat(LONG_LEN));
    assert_eq!(a.application_id(), "a".repeat(LONG_LEN));
    go.send(()).unwrap();
    f.recv(&rx);
    app_go.send(()).unwrap();
    f.recv(&app_rx);
    assert_eq!(a.title(), A_RENAMED);
    assert_eq!(a.application_id(), APP_RENAMED);
    go.send(()).unwrap();
    f.recv(&rx);
    app_go.send(()).unwrap();
    f.recv(&app_rx);
    assert_eq!(f.only().id(), a.id());
    go.send(()).unwrap();
    f.recv(&rx);
    app_go.send(()).unwrap();
    f.recv(&app_rx);
    assert!(f.manager.windows().is_empty());
    go.send(()).unwrap();
    f.recv(&rx);
    session.set_seat_active(false);
    go.send(()).unwrap();
    f.recv(&rx);
    session.set_seat_active(true);
    go.send(()).unwrap();
    f.recv(&rx);
    app_go.send(()).unwrap();
    f.drain();
    app.join().unwrap();
    observer.join().unwrap();
    reg.shutdown();
}

#[test]
fn native_dock_v3_roster_requires_same_owner_even_on_same_connection() {
    use lawn_compositor::{
        session::{session_controller::SessionController, session_state::SessionState},
        wayland::protocols::foreign_toplevel_list::create_foreign_toplevel_list_with_tasks,
    };
    use std::sync::Arc;
    let f = Fixture::with_scene(true);
    let (s, peer) = UnixStream::pair().unwrap();
    let native = f.server.insert_client(s).unwrap().id();
    let create = || {
        let native = native.clone();
        create_foreign_toplevel_list_with_tasks(
            &f.server,
            &f.manager,
            Arc::new(|_| false),
            Some(Arc::new(move |c| c.id() == native)),
        )
        .unwrap()
        .1
    };
    let first = create();
    let second = create();
    let session = SessionController::new(None, None, SessionState::Active);
    session.set_seat_active(true);
    first.observe_session(session.clone());
    second.observe_session(session);
    let (tx, rx) = mpsc::channel();
    let client = thread::spawn(move || {
        let mut c = Client::new(peer);
        let (names, managers) = c.globals.contents().with_list(|globals| {
            (
                globals
                    .iter()
                    .filter(|g| g.interface == "ext_foreign_toplevel_list_v1")
                    .map(|g| g.name)
                    .collect::<Vec<_>>(),
                globals
                    .iter()
                    .filter(|g| g.interface == "lawn_toplevel_task_manager_v1")
                    .map(|g| (g.name, g.version))
                    .collect::<Vec<_>>(),
            )
        });
        assert_eq!(names.len(), 2);
        assert_eq!(managers.len(), 2);
        assert!(managers.iter().all(|&(_, version)| version >= 3));
        let manager: task_manager::LawnToplevelTaskManagerV1 =
            c.globals
                .registry()
                .bind(managers[0].0, 3, &c.q.handle(), ());
        let one: toplevel_list::ExtForeignToplevelListV1 =
            c.globals.registry().bind(names[0], 1, &c.q.handle(), ());
        let two: toplevel_list::ExtForeignToplevelListV1 =
            c.globals.registry().bind(names[1], 1, &c.q.handle(), ());
        c.sync();
        assert!(c.state.events.contains(&Event::TaskAvailable(1)));
        assert!(c.state.foreign_handles.is_empty());
        let mut requests = RosterRequests::default();
        let r1 = requests.request(&mut c, &manager, &one);
        let r2 = requests.request(&mut c, &manager, &two);
        // No assumption about registry order. Exactly the manager's owner
        // can confirm the true empty inventory; another owner is retired.
        use task_manager::RosterStatus::Retired;
        assert!(
            (r1 == Ok(vec![]) && r2 == Err(Retired)) || (r2 == Ok(vec![]) && r1 == Err(Retired)),
            "owner-scoped empty receipts: {r1:?}, {r2:?}"
        );
        one.destroy();
        two.destroy();
        manager.destroy();
        c.sync();
        tx.send(()).unwrap();
    });
    f.recv(&rx);
    f.drain();
    client.join().unwrap();
    first.shutdown();
    second.shutdown();
}
