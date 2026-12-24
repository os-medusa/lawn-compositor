// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

use lawn_compositor::compositor::{
    menu_model::{
        GtkMenuAddress, MenuItem, MenuModel, MenuRole, MenuSignals, MenuToggle, plain_menu_label,
    },
    sub_surface::{SurfaceHierarchy, SurfaceId},
    surface::MenuAddress,
    surface_observer::{ObserverId, SurfaceObserver},
};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

#[derive(Default)]
struct Model {
    calls: RefCell<Vec<(&'static str, i32)>>,
    signals: MenuSignals,
}
impl MenuModel for Model {
    fn item(&self, id: i32) -> Option<MenuItem> {
        (id == 0 || id == 1).then(|| MenuItem {
            id,
            ..Default::default()
        })
    }
    fn refresh(&self, id: i32) {
        self.calls.borrow_mut().push(("refresh", id));
    }
    fn prepare(&self, id: i32) {
        self.calls.borrow_mut().push(("prepare", id));
    }
    fn opened(&self, id: i32) {
        self.calls.borrow_mut().push(("opened", id));
    }
    fn closed(&self, id: i32) {
        self.calls.borrow_mut().push(("closed", id));
    }
    fn activate(&self, id: i32) {
        self.calls.borrow_mut().push(("activate", id));
    }
    fn signals(&self) -> &MenuSignals {
        &self.signals
    }
}
#[test]
fn source_model_defaults_labels_and_about_to_show() {
    let item = MenuItem::default();
    assert_eq!(item.id, 0);
    assert_eq!(item.parent, -1);
    assert!(!item.separator);
    assert!(item.enabled && item.visible);
    assert!(item.icon.is_none() && item.icon_name.is_empty());
    assert!(item.label.is_empty() && item.shortcut.is_empty());
    assert_eq!(item.toggle, MenuToggle::None);
    assert_eq!(item.toggle_state, -1);
    assert!(!item.has_submenu && !item.children_loaded);
    assert!(item.children.is_empty());
    assert_eq!(item.role, MenuRole::None);
    for (input, output) in [
        ("_File", "File"),
        ("Save __As", "Save _As"),
        ("foo_", "foo"),
        ("___", "_"),
        ("____", "__"),
        ("_Файл__", "Файл_"),
        ("", ""),
    ] {
        assert_eq!(plain_menu_label(input), output);
    }
    let m = Model::default();
    assert_eq!(m.root().id, 0);
    assert!(m.item(123).is_none());
    m.about_to_show(1);
    m.refresh(0);
    m.closed(1);
    m.activate(1);
    assert_eq!(
        *m.calls.borrow(),
        [
            ("prepare", 1),
            ("opened", 1),
            ("refresh", 0),
            ("closed", 1),
            ("activate", 1)
        ]
    );
}
#[test]
fn source_menu_signals_reuse_toolkit_subscription_lifetime() {
    let m = Model::default();
    let updates = Rc::new(RefCell::new(Vec::new()));
    let item_changes = Rc::new(RefCell::new(Vec::new()));
    let activation = Rc::new(RefCell::new(Vec::new()));
    let update = {
        let seen = updates.clone();
        m.signals()
            .menu_updated
            .connect(move |id| seen.borrow_mut().push(id))
    };
    let _changes = {
        let seen = item_changes.clone();
        m.signals()
            .item_changed
            .connect(move |id| seen.borrow_mut().push(id))
    };
    let _activation = {
        let seen = activation.clone();
        m.signals()
            .activation_requested
            .connect(move |id| seen.borrow_mut().push(id))
    };
    m.signals().menu_updated.emit(7);
    m.signals().item_changed.emit(4);
    m.signals().activation_requested.emit(3);
    drop(update);
    m.signals().menu_updated.emit(1);
    assert_eq!(*updates.borrow(), [7]);
    assert_eq!(*item_changes.borrow(), [4]);
    assert_eq!(*activation.borrow(), [3]);
}
#[derive(Default)]
struct Recording {
    values: RefCell<Vec<(MenuAddress, GtkMenuAddress, bool, bool)>>,
}
impl SurfaceObserver for Recording {
    fn on_surface_destroying(&self, _: &mut SurfaceHierarchy, _: SurfaceId) {}
    fn on_surface_menu_changed(&self, tree: &mut SurfaceHierarchy, id: SurfaceId) {
        let s = tree.surface(id).unwrap();
        self.values.borrow_mut().push((
            s.menu_address().clone(),
            s.gtk_menu_address().clone(),
            s.main_menu().is_some(),
            s.dock_menu().is_some(),
        ));
    }
}
fn addr(service: &str, path: &str) -> MenuAddress {
    MenuAddress {
        service: service.into(),
        path: path.into(),
    }
}
#[test]
fn source_menu_address_uses_latest_complete_source_and_immediate_fallback() {
    let mut tree = SurfaceHierarchy::default();
    let id = tree.create_surface();
    let owner = Rc::new(Recording::default());
    let erased: Rc<dyn SurfaceObserver> = owner.clone();
    tree.add_surface_observer(id, &erased);
    let s = tree.surface_mut(id).unwrap();
    let one = s.add_menu_source();
    let two = s.add_menu_source();
    let three = s.add_menu_source();
    assert_eq!([one, two, three], [1, 2, 3]);
    assert!(owner.values.borrow().is_empty());
    tree.set_menu_address(id, one, addr("org.example.Old", "/Old"));
    tree.set_menu_address(id, two, addr("org.example.Incomplete", ""));
    tree.set_menu_address(id, three, addr("", "/Incomplete"));
    assert_eq!(owner.values.borrow().len(), 1);
    tree.set_menu_address(id, three, addr("org.example.New", "/New"));
    tree.set_menu_address(id, one, addr("org.example.Replaced", "/Changed"));
    tree.set_menu_address(id, three, addr("org.example.New", "/New"));
    assert_eq!(owner.values.borrow().len(), 2);
    tree.set_menu_address(id, three, addr("", "/New"));
    assert_eq!(owner.values.borrow().len(), 3);
    assert_eq!(
        tree.surface(id).unwrap().menu_address(),
        &addr("org.example.Replaced", "/Changed")
    );
    tree.set_menu_address(id, two, addr("org.example.Middle", "/Middle"));
    tree.remove_menu_source(id, 42);
    tree.remove_menu_source(id, three);
    assert_eq!(owner.values.borrow().len(), 4);
    tree.remove_menu_source(id, two);
    tree.remove_menu_source(id, one);
    tree.set_menu_address(id, two, addr("org.example.NotPresent", "/Absent"));
    assert_eq!(owner.values.borrow().len(), 6);
    assert_eq!(
        tree.surface(id).unwrap().menu_address(),
        &MenuAddress::default()
    );
    assert_eq!(tree.surface_mut(id).unwrap().add_menu_source(), 4);
    tree.commit(id);
    assert_eq!(owner.values.borrow().len(), 6);
}
#[test]
fn source_main_dock_and_gtk_menu_metadata_use_shared_identity() {
    let mut tree = SurfaceHierarchy::default();
    let id = tree.create_surface();
    let owner = Rc::new(Recording::default());
    let erased: Rc<dyn SurfaceObserver> = owner.clone();
    tree.add_surface_observer(id, &erased);
    let incomplete = GtkMenuAddress {
        menubar_path: "/Menubar".into(),
        ..Default::default()
    };
    assert!(!incomplete.has_menus());
    let gtk = GtkMenuAddress {
        bus_name: "org.example.App".into(),
        app_menu_path: "/App".into(),
        window_path: "/Window".into(),
        ..Default::default()
    };
    assert!(gtk.has_menus());
    tree.set_gtk_menu_address(id, gtk.clone());
    tree.set_gtk_menu_address(id, gtk.clone());
    let first: Rc<dyn MenuModel> = Rc::new(Model::default());
    let second: Rc<dyn MenuModel> = Rc::new(Model::default());
    let weak = Rc::downgrade(&first);
    tree.set_main_menu(id, Some(first.clone()));
    tree.set_main_menu(id, Some(first.clone()));
    tree.set_dock_menu(id, Some(first.clone()));
    assert_eq!(owner.values.borrow().len(), 3);
    assert!(Rc::ptr_eq(
        tree.surface(id).unwrap().main_menu().unwrap(),
        &first
    ));
    assert!(Rc::ptr_eq(
        tree.surface(id).unwrap().dock_menu().unwrap(),
        &first
    ));
    drop(first);
    tree.set_main_menu(id, Some(second.clone()));
    assert!(weak.upgrade().is_some());
    tree.set_dock_menu(id, None);
    assert!(weak.upgrade().is_none());
    assert!(Rc::ptr_eq(
        tree.surface(id).unwrap().main_menu().unwrap(),
        &second
    ));
    assert_eq!(tree.surface(id).unwrap().gtk_menu_address(), &gtk);
    tree.set_main_menu(id, None);
    tree.set_main_menu(id, None);
    assert_eq!(owner.values.borrow().len(), 6);
    assert_eq!(owner.values.borrow()[2].2, true);
    assert_eq!(owner.values.borrow()[2].3, true);
    assert!(!owner.values.borrow()[5].2);
    let source = tree.surface_mut(id).unwrap().add_menu_source();
    tree.set_menu_address(id, source, addr(":1.5", "/Menu"));
    tree.set_main_menu(id, Some(second.clone()));
    // The address remains available even with a direct menu model.
    assert_eq!(
        tree.surface(id).unwrap().menu_address(),
        &addr(":1.5", "/Menu")
    );
}
#[test]
fn source_menu_dispatch_respects_registration_removal_during_callback() {
    struct Remove(Cell<Option<ObserverId>>);
    impl SurfaceObserver for Remove {
        fn on_surface_destroying(&self, _: &mut SurfaceHierarchy, _: SurfaceId) {}
        fn on_surface_menu_changed(&self, tree: &mut SurfaceHierarchy, id: SurfaceId) {
            tree.remove_surface_observer(id, self.0.get().unwrap());
        }
    }
    let mut tree = SurfaceHierarchy::default();
    let id = tree.create_surface();
    let remove = Rc::new(Remove(Cell::new(None)));
    let erased: Rc<dyn SurfaceObserver> = remove.clone();
    tree.add_surface_observer(id, &erased);
    let record = Rc::new(Recording::default());
    let erased: Rc<dyn SurfaceObserver> = record.clone();
    remove.0.set(tree.add_surface_observer(id, &erased));
    let source = tree.surface_mut(id).unwrap().add_menu_source();
    tree.set_menu_address(id, source, addr(":1.1", "/M"));
    assert!(record.values.borrow().is_empty());
}
