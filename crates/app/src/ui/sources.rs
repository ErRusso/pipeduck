//! Sources tab: the call stream and the microphone.

use super::widgets::{save, streams};
use super::{rebuild, Ui};
use adw::prelude::*;
use gtk::glib;
use pipeduck_core::config::{Config, ConfiguredMic, ConfiguredSource};
use pipeduck_core::identity::{configured_source_from_identity, display_name};
use std::rc::Rc;

pub fn build(ui: &Rc<Ui>, config: &Config, locked: &mut Vec<gtk::Widget>) -> gtk::Widget {
    let page = adw::PreferencesPage::new();
    let group =
        adw::PreferencesGroup::builder().title("Sources").description("Locked while ducking is running.").build();

    // ---- call stream
    let mut live = streams(&ui.graph);
    // Suggested call apps first (the sort is stable).
    live.sort_by_key(|i| !i.identity().is_suggested_call_app());
    let current = config.voice_source.clone();
    let mut labels: Vec<String> = Vec::new();
    let mut sources: Vec<Option<ConfiguredSource>> = Vec::new();
    let mut selected = 0u32;
    labels.push(match &current {
        Some(v) => format!("{} (saved)", v.display()),
        None => "Not selected".into(),
    });
    sources.push(current.clone());
    for i in &live {
        let id = i.identity();
        let label = display_name(&id);
        if current.as_ref().is_some_and(|v| id.matches_exactly(v)) {
            selected = labels.len() as u32;
        }
        labels.push(if id.is_suggested_call_app() { format!("{label} (suggested)") } else { label.clone() });
        sources.push(Some(configured_source_from_identity(&label, &id)));
    }
    let voice =
        adw::ComboRow::builder().title("Call stream").subtitle("The app whose audio should trigger ducking").build();
    voice.set_model(Some(&gtk::StringList::new(&labels.iter().map(String::as_str).collect::<Vec<_>>())));
    voice.set_selected(selected);
    voice.connect_selected_notify(move |r| {
        if let Some(Some(cs)) = sources.get(r.selected() as usize) {
            let cs = cs.clone();
            save(|c| c.voice_source = Some(cs));
        }
    });
    locked.push(voice.clone().upcast());
    group.add(&voice);

    // One clear call app and nothing chosen yet: offer it in one click.
    if current.is_none() {
        let suggested: Vec<_> = live.iter().filter(|i| i.identity().is_suggested_call_app()).collect();
        if let [one] = suggested.as_slice() {
            let id = one.identity();
            let name = display_name(&id);
            let cs = configured_source_from_identity(&name, &id);
            let row = adw::ActionRow::builder()
                .title(glib::markup_escape_text(&format!("Use {name} as the call stream")))
                .subtitle("Detected a call app that is playing audio")
                .build();
            let b = gtk::Button::builder()
                .label("Use")
                .valign(gtk::Align::Center)
                .css_classes(["suggested-action"])
                .build();
            let ui2 = ui.clone();
            b.connect_clicked(move |_| {
                let cs = cs.clone();
                save(|c| c.voice_source = Some(cs));
                rebuild(&ui2);
            });
            row.add_suffix(&b);
            locked.push(b.upcast());
            group.add(&row);
        }
    }

    // ---- microphone
    let mics: Vec<_> = ui.graph.sources().unwrap_or_default().into_iter().filter(|m| !m.is_monitor).collect();
    let mut mic_labels = vec!["System default".to_string()];
    mic_labels
        .extend(mics.iter().map(|m| if m.description.is_empty() { m.name.clone() } else { m.description.clone() }));
    let mic_sel = config
        .mic_source
        .as_ref()
        .and_then(|c| mics.iter().position(|m| Some(&m.name) == c.name.as_ref()))
        .map_or(0, |p| p as u32 + 1);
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
    group.add(&mic);
    page.add(&group);

    if live.is_empty() && config.voice_source.is_none() {
        let hint = adw::PreferencesGroup::new();
        let status = adw::StatusPage::builder()
            .icon_name("audio-speakers-symbolic")
            .title("No audio is playing")
            .description("Start your call app. It then shows up in the Call stream list.")
            .build();
        status.add_css_class("compact");
        hint.add(&status);
        page.add(&hint);
    }
    page.upcast()
}
