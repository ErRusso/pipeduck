//! The libadwaita settings window and the GTK main loop.
//!
//! Layout: a header bar with four tabs (Home, Sources, Apps, Activity) and a
//! primary menu. Tabs are rebuilt after structural changes (a list gained or
//! lost an entry); a 100 ms timer refreshes the live parts.

mod activity;
mod apps;
mod home;
mod sources;
mod widgets;

use crate::controller::Controller;
use adw::prelude::*;
use gtk::glib;
use pipeduck_core::config::Config;
use pipeduck_core::graph::Graph;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

static TRAY_ACTIVE: AtomicBool = AtomicBool::new(true);

/// Tells the window whether a tray icon is showing (it warns when there is none).
pub fn set_tray_active(on: bool) {
    TRAY_ACTIVE.store(on, Ordering::SeqCst);
}

pub const APP_ID: &str = "io.github.errusso.PipeDuck";

/// What the timer refreshes.
struct Refs {
    home: home::Refs,
    activity: activity::Refs,
    locked: Vec<gtk::Widget>,
}

/// One open settings window.
pub struct Ui {
    pub ctl: Arc<Controller>,
    pub graph: Arc<dyn Graph>,
    pub toasts: adw::ToastOverlay,
    stack: adw::ViewStack,
    pages: RefCell<Vec<gtk::Widget>>,
    refs: RefCell<Option<Refs>>,
    closed: Cell<bool>,
    building: Cell<bool>,
}

type Slot = Rc<RefCell<Option<(adw::ApplicationWindow, Rc<Ui>)>>>;

/// Rebuilds all tabs on the next idle, so the handler that asked for it can finish.
pub fn rebuild(ui: &Rc<Ui>) {
    let ui = ui.clone();
    glib::idle_add_local_once(move || populate(&ui));
}

fn populate(ui: &Rc<Ui>) {
    if ui.closed.get() {
        return;
    }
    let config = Config::load().unwrap_or_default();
    ui.building.set(true);
    let tab = ui.stack.visible_child_name();
    for p in ui.pages.borrow_mut().drain(..) {
        ui.stack.remove(&p);
    }
    let mut locked: Vec<gtk::Widget> = Vec::new();
    let (home_page, home_refs) = home::build(ui, &config, &mut locked);
    let sources_page = sources::build(ui, &config, &mut locked);
    let apps_page = apps::build(ui, &config);
    let (activity_page, activity_refs) = activity::build();
    for (page, name, title, icon) in [
        (&home_page, "home", "Home", "go-home-symbolic"),
        (&sources_page, "sources", "Sources", "audio-input-microphone-symbolic"),
        (&apps_page, "apps", "Apps", "view-list-symbolic"),
        (&activity_page, "activity", "Activity", "document-open-recent-symbolic"),
    ] {
        ui.stack.add_titled_with_icon(page, Some(name), title, icon);
        ui.pages.borrow_mut().push(page.clone());
    }
    if let Some(t) = tab {
        ui.stack.set_visible_child_name(&t);
    }
    *ui.refs.borrow_mut() = Some(Refs { home: home_refs, activity: activity_refs, locked });
    ui.building.set(false);
    refresh(ui);
}

fn refresh(ui: &Ui) {
    let refs = ui.refs.borrow();
    let Some(r) = refs.as_ref() else { return };
    let snap = ui.ctl.live.snapshot();
    home::refresh(&r.home, &snap, &ui.ctl);
    activity::refresh(&r.activity, &snap);
    let lock = snap.state.editing_locked(ui.ctl.is_running(), ui.ctl.quitting());
    for w in &r.locked {
        w.set_sensitive(!lock);
    }
}

fn build_window(
    app: &adw::Application,
    ctl: &Arc<Controller>,
    graph: &Arc<dyn Graph>,
) -> (adw::ApplicationWindow, Rc<Ui>) {
    let win = adw::ApplicationWindow::builder()
        .application(app)
        .title("PipeDuck")
        .default_width(640)
        .default_height(720)
        .build();
    win.set_width_request(360);
    win.set_height_request(294);

    let stack = adw::ViewStack::new();
    let switcher = adw::ViewSwitcher::builder().stack(&stack).policy(adw::ViewSwitcherPolicy::Wide).build();
    let bar = adw::ViewSwitcherBar::builder().stack(&stack).build();

    let menu = gtk::gio::Menu::new();
    let prefs = gtk::gio::Menu::new();
    prefs.append(Some("Start at Login"), Some("app.autostart"));
    prefs.append(Some("Notifications"), Some("app.notifications"));
    menu.append_section(None, &prefs);
    let about = gtk::gio::Menu::new();
    about.append(Some("About PipeDuck"), Some("app.about"));
    about.append(Some("Quit"), Some("app.quit"));
    menu.append_section(None, &about);
    let menu_button = gtk::MenuButton::builder()
        .icon_name("open-menu-symbolic")
        .menu_model(&menu)
        .primary(true)
        .tooltip_text("Main menu")
        .build();
    menu_button.update_property(&[gtk::accessible::Property::Label("Main menu")]);

    let header = adw::HeaderBar::new();
    header.set_title_widget(Some(&switcher));
    header.pack_end(&menu_button);

    let view = adw::ToolbarView::new();
    view.add_top_bar(&header);
    if !TRAY_ACTIVE.load(Ordering::SeqCst) {
        let banner = adw::Banner::new("No tray icon is available. Use this window, or run “pipeduck toggle”.");
        banner.set_revealed(true);
        view.add_top_bar(&banner);
    }
    view.add_bottom_bar(&bar);
    view.set_content(Some(&stack));
    let toasts = adw::ToastOverlay::new();
    toasts.set_child(Some(&view));
    win.set_content(Some(&toasts));

    // Narrow window: tabs move to a bar at the bottom.
    let narrow = adw::Breakpoint::new(adw::BreakpointCondition::new_length(
        adw::BreakpointConditionLengthType::MaxWidth,
        550.0,
        adw::LengthUnit::Sp,
    ));
    narrow.add_setter(&bar, "reveal", Some(&true.to_value()));
    narrow.add_setter(&header, "title-widget", Some(&gtk::Widget::NONE.to_value()));
    win.add_breakpoint(narrow);

    let ui = Rc::new(Ui {
        ctl: ctl.clone(),
        graph: graph.clone(),
        toasts,
        stack,
        pages: RefCell::new(Vec::new()),
        refs: RefCell::new(None),
        closed: Cell::new(false),
        building: Cell::new(false),
    });
    populate(&ui);

    // The lists of playing apps and microphones are read when a tab is built:
    // read them again when the user opens a tab that shows them.
    {
        let weak = Rc::downgrade(&ui);
        ui.stack.connect_visible_child_name_notify(move |s| {
            let Some(ui) = weak.upgrade() else { return };
            if ui.building.get() || ui.closed.get() {
                return;
            }
            if matches!(s.visible_child_name().as_deref(), Some("sources" | "apps")) {
                rebuild(&ui);
            }
        });
    }

    let weak = Rc::downgrade(&ui);
    glib::timeout_add_local(Duration::from_millis(100), move || match weak.upgrade() {
        Some(ui) if !ui.closed.get() => {
            refresh(&ui);
            glib::ControlFlow::Continue
        }
        _ => glib::ControlFlow::Break,
    });
    (win, ui)
}

fn add_actions(app: &adw::Application, ctl: &Arc<Controller>, quit: &Arc<AtomicBool>, slot: &Slot) {
    use gtk::gio::SimpleAction;
    let toggle = SimpleAction::new(ACTION_TOGGLE, None);
    let c = ctl.clone();
    toggle.connect_activate(move |_, _| c.toggle());
    let on = SimpleAction::new(ACTION_ON, None);
    let c = ctl.clone();
    on.connect_activate(move |_, _| c.start());
    let off = SimpleAction::new(ACTION_OFF, None);
    let c = ctl.clone();
    off.connect_activate(move |_, _| c.stop());

    let autostart = SimpleAction::new_stateful("autostart", None, &crate::autostart::enabled().to_variant());
    autostart.connect_activate(|a, _| {
        let on = !a.state().and_then(|s| s.get::<bool>()).unwrap_or(false);
        match crate::autostart::set(on) {
            Ok(()) => a.set_state(&on.to_variant()),
            Err(e) => log::warn!("autostart: {e:#}"),
        }
    });
    let notifications = SimpleAction::new_stateful(
        "notifications",
        None,
        &Config::load().map(|c| c.notifications).unwrap_or(true).to_variant(),
    );
    notifications.connect_activate(|a, _| {
        let on = !a.state().and_then(|s| s.get::<bool>()).unwrap_or(true);
        a.set_state(&on.to_variant());
        widgets::save(|c| c.notifications = on);
    });

    let about = SimpleAction::new("about", None);
    let slot2 = slot.clone();
    about.connect_activate(move |_, _| {
        let parent = slot2.borrow().as_ref().map(|(w, _)| w.clone());
        let dialog = adw::AboutWindow::builder()
            .application_name("PipeDuck")
            .application_icon("pipeduck")
            .developer_name("ErRusso")
            .version(env!("CARGO_PKG_VERSION"))
            .comments("Automatic audio ducking for PipeWire")
            .website("https://github.com/ErRusso/pipeduck")
            .issue_url("https://github.com/ErRusso/pipeduck/issues")
            .license_type(gtk::License::MitX11)
            .build();
        dialog.set_transient_for(parent.as_ref());
        dialog.present();
    });
    let quit_action = SimpleAction::new("quit", None);
    let q = quit.clone();
    quit_action.connect_activate(move |_, _| q.store(true, Ordering::SeqCst));

    for a in [&toggle, &on, &off, &autostart, &notifications, &about, &quit_action] {
        app.add_action(a);
    }
    app.set_accels_for_action("app.toggle", &["<Ctrl>t"]);
    app.set_accels_for_action("app.quit", &["<Ctrl>q"]);
    app.set_accels_for_action("window.close", &["<Ctrl>w"]);
}

/// Runs the GTK main loop on the calling (main) thread until `quit` is set.
pub fn run(ctl: Arc<Controller>, graph: Arc<dyn Graph>, quit: Arc<AtomicBool>, open_at_start: bool) {
    let app = adw::Application::builder().application_id(APP_ID).build();
    let slot: Slot = Rc::default();
    let _hold = app.hold();
    add_actions(&app, &ctl, &quit, &slot);
    {
        let (ctl, graph, slot) = (ctl.clone(), graph.clone(), slot.clone());
        app.connect_activate(move |app| {
            if let Some((w, _)) = slot.borrow().as_ref() {
                w.present();
                return;
            }
            let (win, ui) = build_window(app, &ctl, &graph);
            let slot2 = slot.clone();
            let ui2 = ui.clone();
            win.connect_close_request(move |_| {
                // Hide, keep running in the tray. Dropping the pages breaks the
                // reference cycles between the widgets' handlers and the window.
                ui2.closed.set(true);
                *ui2.refs.borrow_mut() = None;
                for p in ui2.pages.borrow_mut().drain(..) {
                    ui2.stack.remove(&p);
                }
                *slot2.borrow_mut() = None;
                glib::Propagation::Proceed
            });
            *slot.borrow_mut() = Some((win.clone(), ui));
            win.present();
        });
    }
    {
        let app2 = app.clone();
        glib::timeout_add_local(Duration::from_millis(200), move || {
            if quit.load(Ordering::SeqCst) {
                app2.quit();
                return glib::ControlFlow::Break;
            }
            glib::ControlFlow::Continue
        });
    }
    if open_at_start {
        app.connect_startup(|a| a.activate());
    }
    app.run_with_args::<&str>(&[]);
}

/// Asks the running GTK loop (from any thread) to show the window.
pub fn request_open() {
    glib::MainContext::default().invoke(|| {
        if let Some(app) = gtk::gio::Application::default() {
            app.activate();
        }
    });
}

/// Shows a desktop notification (from any thread) if the user enabled them.
pub fn notify(title: &str, body: &str) {
    if !Config::load().map(|c| c.notifications).unwrap_or(true) {
        return;
    }
    let (title, body) = (title.to_string(), body.to_string());
    glib::MainContext::default().invoke(move || {
        if let Some(app) = gtk::gio::Application::default() {
            let n = gtk::gio::Notification::new(&title);
            n.set_body(Some(&body));
            n.set_priority(gtk::gio::NotificationPriority::High);
            app.send_notification(Some("pipeduck-problem"), &n);
        }
    });
}

/// Another PipeDuck owns the lock: ask it (over D-Bus) to show its settings window.
/// Returns true if a running instance answered.
pub fn activate_running_instance() -> bool {
    let app = adw::Application::builder().application_id(APP_ID).build();
    if app.register(gtk::gio::Cancellable::NONE).is_err() || !app.is_remote() {
        return false;
    }
    app.activate();
    // Exiting right after: skip GLib's "did not unregister" warning for a remote proxy.
    std::mem::forget(app);
    true
}

pub const ACTION_TOGGLE: &str = "toggle";
pub const ACTION_ON: &str = "on";
pub const ACTION_OFF: &str = "off";

/// Asks the running instance (over D-Bus) to run one of the actions above.
/// Returns false if no instance answers.
pub fn send_action(name: &str) -> bool {
    let app = adw::Application::builder().application_id(APP_ID).build();
    if app.register(gtk::gio::Cancellable::NONE).is_err() || !app.is_remote() {
        return false;
    }
    app.activate_action(name, None);
    // Make sure the call leaves the process before it exits.
    let ctx = glib::MainContext::default();
    while ctx.pending() {
        ctx.iteration(false);
    }
    std::mem::forget(app);
    true
}

/// Sends one notification through the same path as real problems and exits.
pub fn notify_test() {
    let app = adw::Application::builder().application_id(APP_ID).flags(gtk::gio::ApplicationFlags::NON_UNIQUE).build();
    app.connect_activate(|app| {
        let n = gtk::gio::Notification::new("PipeDuck notification test");
        n.set_body(Some("If you can read this, restore-failure notifications will reach you."));
        app.send_notification(Some("pipeduck-test"), &n);
        let app = app.clone();
        glib::timeout_add_local_once(Duration::from_millis(1500), move || app.quit());
    });
    app.run_with_args::<&str>(&[]);
}
