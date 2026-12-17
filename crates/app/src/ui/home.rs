//! Home tab: on/off, live levels, the main ducking controls and profiles.

use super::widgets::{debounced, icon_button, level_bar, save, spin, toast, toast_undo};
use super::{rebuild, Ui};
use crate::controller::Controller;
use adw::prelude::*;
use pipeduck_core::config::{validate_profile_name, Config, Trigger};
use pipeduck_core::live::{LiveSnapshot, RunState};
use std::cell::Cell;
use std::rc::Rc;

pub struct Refs {
    icon: gtk::Image,
    title: gtk::Label,
    message: gtk::Label,
    toggle: gtk::Button,
    call_row: adw::ActionRow,
    call_bar: gtk::LevelBar,
    mic_row: adw::ActionRow,
    mic_bar: gtk::LevelBar,
    trigger: Rc<Cell<Trigger>>,
}

const TRIGGERS: [Trigger; 3] = [Trigger::Call, Trigger::Mic, Trigger::Both];

fn state_icon(state: RunState) -> &'static str {
    match state {
        RunState::Idle | RunState::Stopping => "audio-volume-muted-symbolic",
        RunState::Ducked => "audio-volume-low-symbolic",
        s if s.attention() => "dialog-warning-symbolic",
        _ => "audio-volume-high-symbolic",
    }
}

fn status_card(ui: &Rc<Ui>) -> (gtk::Box, Refs, gtk::Button) {
    let card = gtk::Box::new(gtk::Orientation::Vertical, 12);
    card.add_css_class("card");
    let inner = gtk::Box::new(gtk::Orientation::Vertical, 10);
    inner.set_margin_top(24);
    inner.set_margin_bottom(24);
    inner.set_margin_start(18);
    inner.set_margin_end(18);

    let icon = gtk::Image::from_icon_name("audio-volume-muted-symbolic");
    icon.set_pixel_size(64);
    let title = gtk::Label::new(Some("Off"));
    title.add_css_class("title-2");
    let message = gtk::Label::new(Some(""));
    message.add_css_class("dim-label");
    message.set_wrap(true);
    message.set_justify(gtk::Justification::Center);
    let toggle = gtk::Button::builder()
        .label("Turn on")
        .halign(gtk::Align::Center)
        .css_classes(["pill", "suggested-action"])
        .tooltip_text("Turn ducking on or off (Ctrl+T)")
        .build();
    {
        let ctl = ui.ctl.clone();
        toggle.connect_clicked(move |_| ctl.toggle());
    }
    inner.append(&icon);
    inner.append(&title);
    inner.append(&message);
    inner.append(&toggle);
    card.append(&inner);

    let call_row = adw::ActionRow::builder().title("Call").build();
    let call_bar = level_bar("Call level");
    call_row.add_suffix(&call_bar);
    let mic_row = adw::ActionRow::builder().title("Microphone").build();
    let mic_bar = level_bar("Microphone level");
    mic_row.add_suffix(&mic_bar);

    let refs = Refs {
        icon,
        title,
        message,
        toggle: toggle.clone(),
        call_row,
        call_bar,
        mic_row,
        mic_bar,
        trigger: Rc::new(Cell::new(Trigger::Call)),
    };
    (card, refs, toggle)
}

pub fn build(ui: &Rc<Ui>, config: &Config, locked: &mut Vec<gtk::Widget>) -> (gtk::Widget, Refs) {
    let s = config.settings.clone();
    let page = adw::PreferencesPage::new();

    // ---- status
    let (card, refs, _toggle) = status_card(ui);
    refs.trigger.set(s.trigger);
    let status = adw::PreferencesGroup::new();
    status.add(&card);
    page.add(&status);

    let levels = adw::PreferencesGroup::builder().title("Live levels").build();
    levels.add(&refs.call_row);
    levels.add(&refs.mic_row);
    page.add(&levels);

    // ---- ducking
    let duck = adw::PreferencesGroup::builder()
        .title("Ducking")
        .description("Changes apply immediately, even while ducking.")
        .build();
    let trigger = adw::ComboRow::builder().title("Trigger").subtitle("What makes the other audio duck").build();
    trigger.set_model(Some(&gtk::StringList::new(&["Call stream", "Microphone", "Call or microphone"])));
    trigger.set_selected(TRIGGERS.iter().position(|t| *t == s.trigger).unwrap_or(0) as u32);
    {
        let seen = refs.trigger.clone();
        trigger.connect_selected_notify(move |r| {
            let t = TRIGGERS[(r.selected() as usize).min(2)];
            seen.set(t);
            save(|c| c.settings.trigger = t);
        });
    }
    locked.push(trigger.clone().upcast());
    duck.add(&trigger);

    let level_row =
        adw::ActionRow::builder().title("Duck to").subtitle("Volume of other audio while someone talks").build();
    let scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, 0.0, 100.0, 1.0);
    scale.set_value(f64::from(s.duck_percent));
    scale.set_draw_value(true);
    scale.set_value_pos(gtk::PositionType::Right);
    scale.set_digits(0);
    scale.set_size_request(180, -1);
    scale.set_valign(gtk::Align::Center);
    scale.update_property(&[gtk::accessible::Property::Label("Duck to, percent")]);
    {
        let on = debounced(|v| save(|c| c.settings.duck_percent = v as i32));
        scale.connect_value_changed(move |sc| on(sc.value()));
    }
    level_row.add_suffix(&scale);
    duck.add(&level_row);

    let fine = adw::ExpanderRow::builder().title("Fine tuning").subtitle("Sensitivity, hold time and fades").build();
    fine.add_row(&spin(
        "Call sensitivity",
        "Lower reacts to quieter speech",
        0.0025,
        0.2,
        0.0025,
        4,
        s.vad_threshold,
        |v| save(|c| c.settings.vad_threshold = v),
    ));
    fine.add_row(&spin(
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
    fine.add_row(&spin(
        "Hold",
        "Keep ducking this long after speech stops (ms)",
        0.0,
        4000.0,
        50.0,
        0,
        f64::from(s.hold_ms),
        |v| save(|c| c.settings.hold_ms = v as i32),
    ));
    fine.add_row(&spin(
        "Fade out",
        "How quickly audio ducks (ms)",
        0.0,
        2000.0,
        10.0,
        0,
        f64::from(s.attack_fade_ms),
        |v| save(|c| c.settings.attack_fade_ms = v as i32),
    ));
    fine.add_row(&spin(
        "Fade in",
        "How quickly audio comes back (ms)",
        0.0,
        3000.0,
        10.0,
        0,
        f64::from(s.release_fade_ms),
        |v| save(|c| c.settings.release_fade_ms = v as i32),
    ));
    duck.add(&fine);
    page.add(&duck);

    // ---- profiles
    page.add(&profiles(ui, config, locked));

    (page.upcast(), refs)
}

fn profiles(ui: &Rc<Ui>, config: &Config, locked: &mut Vec<gtk::Widget>) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::builder()
        .title("Profiles")
        .description("Switch between saved setups, for example meeting and gaming.")
        .build();
    let names: Vec<String> = config.profiles.keys().cloned().collect();
    let mut items = vec!["None".to_string()];
    items.extend(names.iter().cloned());
    let combo = adw::ComboRow::builder().title("Profile").build();
    combo.set_model(Some(&gtk::StringList::new(&items.iter().map(String::as_str).collect::<Vec<_>>())));
    let active = config.active_profile.as_ref().and_then(|a| names.iter().position(|n| n == a)).map_or(0, |p| p + 1);
    combo.set_selected(active as u32);
    {
        let (ui2, names) = (ui.clone(), names.clone());
        combo.connect_selected_notify(move |r| {
            let i = r.selected() as usize;
            if i == 0 {
                save(|c| c.active_profile = None);
                rebuild(&ui2);
                return;
            }
            let Some(name) = names.get(i - 1).cloned() else { return };
            if let Err(e) = Config::update(|c| c.apply_profile(&name)).and_then(|r| r) {
                log::warn!("could not apply profile: {e:#}");
                toast(&ui2, "Could not apply the profile");
            }
            rebuild(&ui2);
        });
    }
    locked.push(combo.clone().upcast());
    if let Some(name) = config.active_profile.clone().filter(|n| config.profiles.contains_key(n)) {
        let del = icon_button("user-trash-symbolic", &format!("Delete profile {name}"));
        let ui2 = ui.clone();
        let (profile, n2) = (config.profiles[&name].clone(), name.clone());
        del.connect_clicked(move |_| {
            let n = n2.clone();
            save(|c| {
                c.profiles.remove(&n);
                c.active_profile = None;
            });
            let (ui3, restore, n3) = (ui2.clone(), profile.clone(), n2.clone());
            toast_undo(&ui2, &format!("Deleted profile {n2}"), move || {
                save(|c| {
                    c.profiles.insert(n3.clone(), restore.clone());
                    c.active_profile = Some(n3.clone());
                });
                rebuild(&ui3);
            });
            rebuild(&ui2);
        });
        combo.add_suffix(&del);
    }
    group.add(&combo);

    let save_row = adw::ActionRow::builder()
        .title("Save current settings…")
        .subtitle("Store the settings and sources as a profile")
        .activatable(true)
        .build();
    save_row.add_prefix(&gtk::Image::from_icon_name("document-save-symbolic"));
    {
        let ui2 = ui.clone();
        save_row.connect_activated(move |row| ask_profile_name(&ui2, row));
    }
    group.add(&save_row);
    group
}

fn ask_profile_name(ui: &Rc<Ui>, from: &adw::ActionRow) {
    let Some(window) = from.root().and_then(|r| r.downcast::<gtk::Window>().ok()) else { return };
    let dialog = adw::MessageDialog::new(
        Some(&window),
        Some("Save profile"),
        Some("Use letters, digits, “-” or “_”. An existing profile with this name is replaced."),
    );
    dialog.add_responses(&[("cancel", "Cancel"), ("save", "Save")]);
    dialog.set_response_appearance("save", adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some("save"));
    dialog.set_close_response("cancel");
    let entry = gtk::Entry::builder().placeholder_text("meeting").activates_default(true).build();
    entry.update_property(&[gtk::accessible::Property::Label("Profile name")]);
    dialog.set_extra_child(Some(&entry));
    dialog.set_response_enabled("save", false);
    {
        let d = dialog.clone();
        entry.connect_changed(move |e| {
            let ok = validate_profile_name(e.text().as_str()).is_ok();
            d.set_response_enabled("save", ok);
            if ok || e.text().is_empty() {
                e.remove_css_class("error");
            } else {
                e.add_css_class("error");
            }
        });
    }
    let ui2 = ui.clone();
    dialog.connect_response(None, move |_, response| {
        if response != "save" {
            return;
        }
        let name = entry.text().to_string();
        if validate_profile_name(&name).is_err() {
            return;
        }
        save(|c| {
            let p = c.snapshot_profile();
            c.profiles.insert(name.clone(), p);
            c.active_profile = Some(name.clone());
        });
        toast(&ui2, &format!("Saved profile {name}"));
        rebuild(&ui2);
    });
    dialog.present();
}

pub fn refresh(r: &Refs, snap: &LiveSnapshot, ctl: &Controller) {
    r.icon.set_icon_name(Some(state_icon(snap.state)));
    let want = if snap.state.attention() {
        "warning"
    } else if snap.state.visible() {
        "accent"
    } else {
        ""
    };
    for c in ["warning", "accent"] {
        if c != want && r.icon.has_css_class(c) {
            r.icon.remove_css_class(c);
        }
    }
    if !want.is_empty() && !r.icon.has_css_class(want) {
        r.icon.add_css_class(want);
    }
    r.title.set_text(snap.state.label());
    r.message.set_text(&snap.message);
    let busy = !snap.state.can_toggle(ctl.quitting());
    r.toggle.set_sensitive(!busy);
    r.toggle.set_label(if ctl.is_running() { "Turn off" } else { "Turn on" });
    r.call_bar.set_value((snap.call_level / (snap.call_start_threshold.max(0.001) * 4.0)).clamp(0.0, 1.0));
    r.mic_bar.set_value((snap.mic_level / (snap.mic_start_threshold.max(0.001) * 4.0)).clamp(0.0, 1.0));
    let t = r.trigger.get();
    r.call_row.set_visible(t.wants_call());
    r.mic_row.set_visible(t.wants_mic());
}
