//! Small shared helpers for the settings window.

use super::Ui;
use adw::prelude::*;
use gtk::glib;
use pipeduck_core::config::Config;
use pipeduck_core::graph::{Graph, SinkInput};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

/// Writes one change to the config file and logs a failure.
pub fn save(change: impl FnOnce(&mut Config)) {
    if let Err(e) = Config::update(change) {
        log::warn!("could not save the config: {e:#}");
    }
}

/// Playback streams that are playing now.
pub fn streams(graph: &Arc<dyn Graph>) -> Vec<SinkInput> {
    graph.sink_inputs().unwrap_or_default().into_iter().filter(|i| i.identity().is_playback_stream()).collect()
}

/// Wraps `on` so that a burst of calls (a dragged slider) saves only once,
/// 250 ms after the last one.
pub fn debounced(on: impl Fn(f64) + 'static) -> impl Fn(f64) + 'static {
    let pending: Rc<RefCell<Option<glib::SourceId>>> = Rc::default();
    let on = Rc::new(on);
    move |v| {
        if let Some(id) = pending.borrow_mut().take() {
            id.remove();
        }
        let on = on.clone();
        let p2 = pending.clone();
        let id = glib::timeout_add_local_once(Duration::from_millis(250), move || {
            p2.borrow_mut().take();
            on(v);
        });
        *pending.borrow_mut() = Some(id);
    }
}

#[allow(clippy::too_many_arguments)]
pub fn spin(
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
    let on = debounced(on);
    row.connect_value_notify(move |r| on(r.value()));
    row
}

/// A flat icon-only button with a tooltip and an accessible name.
pub fn icon_button(icon: &str, label: &str) -> gtk::Button {
    let b = gtk::Button::builder()
        .icon_name(icon)
        .valign(gtk::Align::Center)
        .css_classes(["flat"])
        .tooltip_text(label)
        .build();
    b.update_property(&[gtk::accessible::Property::Label(label)]);
    b
}

pub fn level_bar(label: &str) -> gtk::LevelBar {
    let b = gtk::LevelBar::for_interval(0.0, 1.0);
    b.set_valign(gtk::Align::Center);
    b.set_size_request(160, -1);
    b.update_property(&[gtk::accessible::Property::Label(label)]);
    b
}

/// A short message with an Undo button.
pub fn toast_undo(ui: &Ui, message: &str, undo: impl Fn() + 'static) {
    let toast = adw::Toast::new(message);
    toast.set_button_label(Some("Undo"));
    toast.set_timeout(6);
    toast.connect_button_clicked(move |_| undo());
    ui.toasts.add_toast(toast);
}

pub fn toast(ui: &Ui, message: &str) {
    ui.toasts.add_toast(adw::Toast::new(message));
}

/// A "+" menu button whose popover lists `labels`; choosing one calls `choose(index)`.
/// Shows `empty` when the list is empty.
pub fn add_menu(tooltip: &str, labels: &[String], empty: &str, choose: impl Fn(usize) + 'static) -> gtk::MenuButton {
    let btn = gtk::MenuButton::builder()
        .icon_name("list-add-symbolic")
        .valign(gtk::Align::Center)
        .css_classes(["flat"])
        .tooltip_text(tooltip)
        .build();
    btn.update_property(&[gtk::accessible::Property::Label(tooltip)]);
    let pop = gtk::Popover::new();
    let list = gtk::Box::new(gtk::Orientation::Vertical, 2);
    let choose = Rc::new(choose);
    for (i, l) in labels.iter().enumerate() {
        let b = gtk::Button::builder().label(l).css_classes(["flat"]).build();
        let (pop2, choose) = (pop.clone(), choose.clone());
        b.connect_clicked(move |_| {
            pop2.popdown();
            choose(i);
        });
        list.append(&b);
    }
    if labels.is_empty() {
        let l = gtk::Label::new(Some(empty));
        l.add_css_class("dim-label");
        l.set_margin_top(6);
        l.set_margin_bottom(6);
        l.set_margin_start(6);
        l.set_margin_end(6);
        list.append(&l);
    }
    pop.set_child(Some(&list));
    btn.set_popover(Some(&pop));
    btn
}

/// An empty-state row for a group.
pub fn empty_row(text: &str) -> adw::ActionRow {
    let r = adw::ActionRow::builder().title(glib::markup_escape_text(text)).build();
    r.add_css_class("dim-label");
    r.set_activatable(false);
    r
}
