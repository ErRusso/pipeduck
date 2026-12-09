//! The libadwaita settings window and the GTK main loop.

use crate::controller::Controller;
use adw::prelude::*;
use gtk::glib;
use pipeduck_core::config::{validate_profile_name, Config, ConfiguredMic, ConfiguredSource, Trigger};
use pipeduck_core::graph::{Graph, SinkInput};
use pipeduck_core::identity::{configured_source_from_identity, display_name};
use pipeduck_core::live::HistoryKind;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

pub const APP_ID: &str = "io.github.errusso.PipeDuck";

type Window = Rc<RefCell<Option<adw::ApplicationWindow>>>;

fn save(change: impl FnOnce(&mut Config)) {
    if let Err(e) = Config::update(change) {
        log::warn!("could not save the config: {e:#}");
    }
}

#[allow(clippy::too_many_arguments)]
fn spin(
    title: &str,
    subtitle: &str,
    min: f64,
    max: f64,
    step: f64,
    digits: u32,
    value: f64,
    on: impl Fn(f64) + 'static,
) -> adw::SpinRow {
    let row = adw::SpinRow::with_range(min, max, step);
    row.set_title(title);
    row.set_subtitle(subtitle);
    row.set_digits(digits);
    row.set_value(value);
    let pending: Rc<RefCell<Option<glib::SourceId>>> = Rc::default();
    let on = Rc::new(on);
    row.connect_value_notify(move |r| {
        // Debounce: dragging must not rewrite the config file for every step.
        if let Some(id) = pending.borrow_mut().take() {
            id.remove();
        }
        let v = r.value();
        let on = on.clone();
        let p2 = pending.clone();
        let id = glib::timeout_add_local_once(Duration::from_millis(250), move || {
            p2.borrow_mut().take();
            on(v);
        });
        *pending.borrow_mut() = Some(id);
    });
    row
}

fn streams(graph: &Arc<dyn Graph>) -> Vec<SinkInput> {
    graph.sink_inputs().unwrap_or_default().into_iter().filter(|i| i.identity().is_playback_stream()).collect()
}

struct Page {
    widget: adw::PreferencesPage,
    locked_rows: Vec<gtk::Widget>,
    status: adw::ActionRow,
    call_bar: gtk::LevelBar,
    mic_bar: gtk::LevelBar,
    stats: adw::ActionRow,
    history: adw::PreferencesGroup,
    history_rows: RefCell<Vec<gtk::Widget>>,
    revision: std::cell::Cell<u64>,
    toggle: gtk::Button,
}

fn level_bar() -> gtk::LevelBar {
    let b = gtk::LevelBar::for_interval(0.0, 1.0);
    b.set_valign(gtk::Align::Center);
    b.set_size_request(180, -1);
    b
}

fn build_page(ctl: &Arc<Controller>, graph: &Arc<dyn Graph>, window: &Window) -> Rc<Page> {
    let config = Config::load().unwrap_or_default();
    let s = config.settings.clone();
    let page = adw::PreferencesPage::new();
    let mut locked: Vec<gtk::Widget> = Vec::new();

    // ---- status
    let status_group = adw::PreferencesGroup::builder().title("Status").build();
    let status = adw::ActionRow::builder().title("Off").build();
    let toggle =
        gtk::Button::builder().label("Turn on").valign(gtk::Align::Center).css_classes(["suggested-action"]).build();
    {
        let ctl = ctl.clone();
        toggle.connect_clicked(move |_| ctl.toggle());
    }
    status.add_suffix(&toggle);
    status_group.add(&status);
    let call_row = adw::ActionRow::builder().title("Call level").build();
    let call_bar = level_bar();
    call_row.add_suffix(&call_bar);
    status_group.add(&call_row);
    let mic_row = adw::ActionRow::builder().title("Microphone level").build();
    let mic_bar = level_bar();
    mic_row.add_suffix(&mic_bar);
    status_group.add(&mic_row);
    let stats = adw::ActionRow::builder().title("This session").build();
    status_group.add(&stats);
    page.add(&status_group);

    // ---- ducking
    let duck = adw::PreferencesGroup::builder()
        .title("Ducking")
        .description("Changes apply immediately, even while ducking.")
        .build();
    let trigger = adw::ComboRow::builder().title("Trigger").subtitle("What makes the other audio duck").build();
    trigger.set_model(Some(&gtk::StringList::new(&["Call stream", "Microphone", "Call or microphone"])));
    let triggers = [Trigger::Call, Trigger::Mic, Trigger::Both];
    trigger.set_selected(triggers.iter().position(|t| *t == s.trigger).unwrap_or(0) as u32);
    trigger.connect_selected_notify(move |r| {
        let t = triggers[(r.selected() as usize).min(2)];
        save(|c| c.settings.trigger = t);
    });
    locked.push(trigger.clone().upcast());
    duck.add(&trigger);
    duck.add(&spin(
        "Duck to",
        "Volume of other audio while someone talks (%)",
        0.0,
        100.0,
        1.0,
        0,
        s.duck_percent as f64,
        |v| save(|c| c.settings.duck_percent = v as i32),
    ));
    duck.add(&spin(
        "Call sensitivity",
        "Lower reacts to quieter speech",
        0.0025,
        0.2,
        0.0025,
        4,
        s.vad_threshold,
        |v| save(|c| c.settings.vad_threshold = v),
    ));
    duck.add(&spin(
        "Microphone sensitivity",
        "Threshold for your own voice",
        0.0025,
        0.2,
        0.0025,
        4,
        s.mic_vad_threshold,
        |v| {
            save(|c| {
                c.settings.mic_follows_call = false;
                c.settings.mic_vad_threshold = v;
            })
        },
    ));
    duck.add(&spin(
        "Hold",
        "Keep ducking this long after speech stops (ms)",
        0.0,
        4000.0,
        50.0,
        0,
        s.hold_ms as f64,
        |v| save(|c| c.settings.hold_ms = v as i32),
    ));
    duck.add(&spin("Fade out", "How quickly audio ducks (ms)", 0.0, 2000.0, 10.0, 0, s.attack_fade_ms as f64, |v| {
        save(|c| c.settings.attack_fade_ms = v as i32)
    }));
    duck.add(&spin(
        "Fade in",
        "How quickly audio comes back (ms)",
        0.0,
        3000.0,
        10.0,
        0,
        s.release_fade_ms as f64,
        |v| save(|c| c.settings.release_fade_ms = v as i32),
    ));
    page.add(&duck);

    // ---- sources
    let src = adw::PreferencesGroup::builder().title("Sources").description("Locked while ducking is running.").build();
    let live_streams = streams(graph);
    let mut labels: Vec<String> = Vec::new();
    let mut stream_sources: Vec<Option<ConfiguredSource>> = Vec::new();
    let current_voice = config.voice_source.clone();
    let mut selected = 0u32;
    labels.push(match &current_voice {
        Some(v) => format!("{} (saved)", v.display()),
        None => "Not selected".into(),
    });
    stream_sources.push(current_voice.clone());
    for i in &live_streams {
        let id = i.identity();
        let label = display_name(&id);
        let cs = configured_source_from_identity(&label, &id);
        if current_voice.as_ref().is_some_and(|v| id.matches_exactly(v)) {
            selected = labels.len() as u32;
        }
        labels.push(label);
        stream_sources.push(Some(cs));
    }
    let voice =
        adw::ComboRow::builder().title("Call stream").subtitle("The app whose audio should trigger ducking").build();
    voice.set_model(Some(&gtk::StringList::new(&labels.iter().map(String::as_str).collect::<Vec<_>>())));
    voice.set_selected(selected);
    voice.connect_selected_notify(move |r| {
        if let Some(Some(cs)) = stream_sources.get(r.selected() as usize) {
            let cs = cs.clone();
            save(|c| c.voice_source = Some(cs));
        }
    });
    locked.push(voice.clone().upcast());
    src.add(&voice);

    let mics: Vec<_> = graph.sources().unwrap_or_default().into_iter().filter(|m| !m.is_monitor).collect();
    let mut mic_labels = vec!["System default".to_string()];
    mic_labels
        .extend(mics.iter().map(|m| if m.description.is_empty() { m.name.clone() } else { m.description.clone() }));
    let mic_sel = config
        .mic_source
        .as_ref()
        .and_then(|c| mics.iter().position(|m| Some(&m.name) == c.name.as_ref()))
        .map(|p| p as u32 + 1)
        .unwrap_or(0);
    let mic =
        adw::ComboRow::builder().title("Microphone").subtitle("Used when the trigger includes the microphone").build();
    mic.set_model(Some(&gtk::StringList::new(&mic_labels.iter().map(String::as_str).collect::<Vec<_>>())));
    mic.set_selected(mic_sel);
    let mic_data: Vec<(String, String)> = mics.iter().map(|m| (m.name.clone(), m.description.clone())).collect();
    mic.connect_selected_notify(move |r| {
        let i = r.selected() as usize;
        save(|c| {
            c.mic_source = if i == 0 {
                None
            } else {
                mic_data.get(i - 1).map(|(n, d)| ConfiguredMic {
                    name: Some(n.clone()),
                    label: Some(d.clone()).filter(|d| !d.is_empty()),
                })
            }
        });
    });
    locked.push(mic.clone().upcast());
    src.add(&mic);
    page.add(&src);

    // ---- never duck
    let never = adw::PreferencesGroup::builder()
        .title("Never duck")
        .description("These apps keep playing at full volume.")
        .build();
    let add_btn = gtk::MenuButton::builder()
        .icon_name("list-add-symbolic")
        .valign(gtk::Align::Center)
        .css_classes(["flat"])
        .tooltip_text("Add a playing app")
        .build();
    let pop = gtk::Popover::new();
    let pop_box = gtk::Box::new(gtk::Orientation::Vertical, 2);
    pop.set_child(Some(&pop_box));
    add_btn.set_popover(Some(&pop));
    never.set_header_suffix(Some(&add_btn));
    for src_cfg in &config.never_duck {
        let row = adw::ActionRow::builder().title(glib::markup_escape_text(&src_cfg.display())).build();
        let rm = gtk::Button::builder()
            .icon_name("user-trash-symbolic")
            .valign(gtk::Align::Center)
            .css_classes(["flat"])
            .build();
        let target = src_cfg.clone();
        let w = window.clone();
        let (c2, g2) = (ctl.clone(), graph.clone());
        rm.connect_clicked(move |_| {
            save(|c| c.never_duck.retain(|s| s != &target));
            rebuild(&w, &c2, &g2);
        });
        row.add_suffix(&rm);
        never.add(&row);
    }
    for i in &live_streams {
        let id = i.identity();
        if config.never_duck.iter().any(|n| id.matches_exactly(n)) {
            continue;
        }
        let label = display_name(&id);
        let cs = configured_source_from_identity(&label, &id);
        let b = gtk::Button::builder().label(&label).css_classes(["flat"]).build();
        let (w, c2, g2, pop2) = (window.clone(), ctl.clone(), graph.clone(), pop.clone());
        b.connect_clicked(move |_| {
            pop2.popdown();
            let cs = cs.clone();
            save(|c| c.never_duck.push(cs));
            rebuild(&w, &c2, &g2);
        });
        pop_box.append(&b);
    }
    if pop_box.first_child().is_none() {
        pop_box.append(&gtk::Label::new(Some("No other apps are playing")));
    }
    page.add(&never);

    // ---- profiles
    let prof = adw::PreferencesGroup::builder()
        .title("Profiles")
        .description("Save the current settings and sources under a name.")
        .build();
    let name_row = adw::EntryRow::builder().title("New profile name").build();
    let save_btn = gtk::Button::builder().label("Save").valign(gtk::Align::Center).build();
    {
        let (e, w, c2, g2) = (name_row.clone(), window.clone(), ctl.clone(), graph.clone());
        save_btn.connect_clicked(move |_| {
            let name = e.text().to_string();
            if validate_profile_name(&name).is_ok() {
                save(|c| {
                    let p = c.snapshot_profile();
                    c.profiles.insert(name.clone(), p);
                    c.active_profile = Some(name.clone());
                });
                rebuild(&w, &c2, &g2);
            } else {
                e.add_css_class("error");
            }
        });
    }
    name_row.add_suffix(&save_btn);
    prof.add(&name_row);
    for name in config.profiles.keys() {
        let active = config.active_profile.as_deref() == Some(name.as_str());
        let row = adw::ActionRow::builder()
            .title(glib::markup_escape_text(name))
            .subtitle(if active { "Active" } else { "" })
            .build();
        let apply = gtk::Button::builder().label("Use").valign(gtk::Align::Center).build();
        let del = gtk::Button::builder()
            .icon_name("user-trash-symbolic")
            .valign(gtk::Align::Center)
            .css_classes(["flat"])
            .build();
        locked.push(apply.clone().upcast());
        {
            let (n, w, c2, g2) = (name.clone(), window.clone(), ctl.clone(), graph.clone());
            apply.connect_clicked(move |_| {
                if let Err(e) = Config::update(|c| c.apply_profile(&n)).and_then(|r| r) {
                    log::warn!("could not apply profile: {e:#}");
                }
                rebuild(&w, &c2, &g2);
            });
        }
        {
            let (n, w, c2, g2) = (name.clone(), window.clone(), ctl.clone(), graph.clone());
            del.connect_clicked(move |_| {
                save(|c| {
                    if c.active_profile.as_deref() == Some(n.as_str()) {
                        c.active_profile = None;
                    }
                    c.profiles.remove(&n);
                });
                rebuild(&w, &c2, &g2);
            });
        }
        row.add_suffix(&apply);
        row.add_suffix(&del);
        prof.add(&row);
    }
    page.add(&prof);

    // ---- options
    let opts = adw::PreferencesGroup::builder().title("General").build();
    let notif = adw::SwitchRow::builder()
        .title("Notifications")
        .subtitle("Tell me when audio could not be restored")
        .active(config.notifications)
        .build();
    notif.connect_active_notify(|r| {
        let v = r.is_active();
        save(|c| c.notifications = v);
    });
    opts.add(&notif);
    let auto = adw::SwitchRow::builder()
        .title("Start at login")
        .subtitle("Launch PipeDuck in the tray when you log in")
        .active(crate::autostart::enabled())
        .build();
    auto.connect_active_notify(|r| {
        if let Err(e) = crate::autostart::set(r.is_active()) {
            log::warn!("autostart: {e:#}");
        }
    });
    opts.add(&auto);
    page.add(&opts);

    // ---- activity
    let history = adw::PreferencesGroup::builder().title("Activity").build();
    page.add(&history);

    Rc::new(Page {
        widget: page,
        locked_rows: locked,
        status,
        call_bar,
        mic_bar,
        stats,
        history,
        history_rows: RefCell::new(Vec::new()),
        revision: std::cell::Cell::new(u64::MAX),
        toggle,
    })
}

fn refresh(page: &Page, ctl: &Arc<Controller>) {
    let snap = ctl.live.snapshot();
    page.status.set_title(snap.state.label());
    page.status.set_subtitle(&glib::markup_escape_text(&snap.message));
    page.call_bar.set_value((snap.call_level / (snap.call_start_threshold.max(0.001) * 4.0)).clamp(0.0, 1.0));
    page.mic_bar.set_value((snap.mic_level / (snap.mic_start_threshold.max(0.001) * 4.0)).clamp(0.0, 1.0));
    page.stats.set_subtitle(&format!("{} duck(s), {} s ducked", snap.duck_count, snap.ducked_now().as_secs()));
    let busy = !snap.state.can_toggle(ctl.quitting());
    page.toggle.set_sensitive(!busy);
    page.toggle.set_label(if ctl.is_running() { "Turn off" } else { "Turn on" });
    let lock = snap.state.editing_locked(ctl.is_running(), ctl.quitting());
    for w in &page.locked_rows {
        w.set_sensitive(!lock);
    }
    if snap.revision != page.revision.get() {
        page.revision.set(snap.revision);
        for r in page.history_rows.borrow_mut().drain(..) {
            page.history.remove(&r);
        }
        if snap.history.is_empty() {
            let r = adw::ActionRow::builder().title("Nothing yet").build();
            page.history.add(&r);
            page.history_rows.borrow_mut().push(r.upcast());
        }
        for e in snap.history.iter().rev().take(15) {
            let t: chrono_free::Hms = chrono_free::Hms::from(e.at);
            let mark = match e.kind {
                HistoryKind::Ducked => "▼",
                HistoryKind::Released => "▲",
                HistoryKind::Problem => "⚠",
                _ => "•",
            };
            let r = adw::ActionRow::builder()
                .title(glib::markup_escape_text(&e.text))
                .subtitle(format!("{mark} {t}"))
                .build();
            page.history.add(&r);
            page.history_rows.borrow_mut().push(r.upcast());
        }
    }
}

mod chrono_free {
    use std::time::{SystemTime, UNIX_EPOCH};
    pub struct Hms(String);
    impl From<SystemTime> for Hms {
        fn from(t: SystemTime) -> Self {
            // Local time via libc, without pulling in a date crate.
            let secs = t.duration_since(UNIX_EPOCH).map(|d| d.as_secs() as libc::time_t).unwrap_or(0);
            let mut tm: libc::tm = unsafe { std::mem::zeroed() };
            unsafe { libc::localtime_r(&secs, &mut tm) };
            Hms(format!("{:02}:{:02}:{:02}", tm.tm_hour, tm.tm_min, tm.tm_sec))
        }
    }
    impl std::fmt::Display for Hms {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str(&self.0)
        }
    }
}

fn rebuild(window: &Window, ctl: &Arc<Controller>, graph: &Arc<dyn Graph>) {
    // Rebuild on the next idle so the signal handler that asked for it can finish.
    let (w, c, g) = (window.clone(), ctl.clone(), graph.clone());
    glib::idle_add_local_once(move || {
        if let Some(win) = w.borrow().as_ref() {
            install(win, &w, &c, &g);
        }
    });
}

fn install(win: &adw::ApplicationWindow, window: &Window, ctl: &Arc<Controller>, graph: &Arc<dyn Graph>) {
    let page = build_page(ctl, graph, window);
    refresh(&page, ctl);
    let header = adw::HeaderBar::new();
    let view = adw::ToolbarView::new();
    view.add_top_bar(&header);
    view.set_content(Some(&page.widget));
    win.set_content(Some(&view));
    let (p, c) = (page.clone(), ctl.clone());
    let weak = win.downgrade();
    glib::timeout_add_local(Duration::from_millis(100), move || {
        // Stop when this page is no longer the window's content.
        let Some(win) = weak.upgrade() else { return glib::ControlFlow::Break };
        let current = win.content().and_then(|c| c.downcast::<adw::ToolbarView>().ok()).and_then(|v| v.content());
        if current.as_ref() != Some(p.widget.upcast_ref::<gtk::Widget>()) {
            return glib::ControlFlow::Break;
        }
        refresh(&p, &c);
        glib::ControlFlow::Continue
    });
}

/// Runs the GTK main loop on the calling (main) thread until `quit` is set.
pub fn run(ctl: Arc<Controller>, graph: Arc<dyn Graph>, quit: Arc<AtomicBool>, open_at_start: bool) {
    let app = adw::Application::builder().application_id(APP_ID).build();
    let window: Window = Rc::default();
    let _hold = app.hold();
    {
        let (ctl, graph, window) = (ctl.clone(), graph.clone(), window.clone());
        app.connect_activate(move |app| {
            if let Some(w) = window.borrow().as_ref() {
                w.present();
                return;
            }
            let win = adw::ApplicationWindow::builder()
                .application(app)
                .title("PipeDuck")
                .default_width(560)
                .default_height(760)
                .build();
            let w2 = window.clone();
            win.connect_close_request(move |_| {
                // Hide, keep running in the tray.
                *w2.borrow_mut() = None;
                glib::Propagation::Proceed
            });
            *window.borrow_mut() = Some(win.clone());
            install(&win, &window, &ctl, &graph);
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
