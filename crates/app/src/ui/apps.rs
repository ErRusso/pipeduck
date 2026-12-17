//! Apps tab: the never-duck list and per-app duck levels.

use super::widgets::{add_menu, empty_row, icon_button, save, spin, streams, toast_undo};
use super::{rebuild, Ui};
use adw::prelude::*;
use gtk::glib;
use pipeduck_core::config::{AppLevel, Config};
use pipeduck_core::identity::{configured_source_from_identity, display_name};
use std::rc::Rc;

pub fn build(ui: &Rc<Ui>, config: &Config) -> gtk::Widget {
    let page = adw::PreferencesPage::new();
    let live = streams(&ui.graph);

    // ---- never duck
    let never = adw::PreferencesGroup::builder()
        .title("Never duck")
        .description("These apps keep playing at full volume.")
        .build();
    let candidates: Vec<_> = live
        .iter()
        .map(|i| i.identity())
        .filter(|id| !config.never_duck.iter().any(|n| id.matches_exactly(n)))
        .collect();
    let labels: Vec<String> = candidates.iter().map(display_name).collect();
    {
        let (ui2, ids) = (ui.clone(), candidates.clone());
        never.set_header_suffix(Some(&add_menu("Add a playing app", &labels, "No other apps are playing", move |i| {
            let id = &ids[i];
            let cs = configured_source_from_identity(&display_name(id), id);
            save(|c| c.never_duck.push(cs));
            rebuild(&ui2);
        })));
    }
    if config.never_duck.is_empty() {
        never.add(&empty_row("No apps yet. Add a playing app with +."));
    }
    for entry in &config.never_duck {
        let row = adw::ActionRow::builder().title(glib::markup_escape_text(&entry.display())).build();
        let rm = icon_button("user-trash-symbolic", &format!("Remove {} from the never-duck list", entry.display()));
        let (ui2, target) = (ui.clone(), entry.clone());
        rm.connect_clicked(move |_| {
            let t = target.clone();
            save(|c| c.never_duck.retain(|s| s != &t));
            let (ui3, back) = (ui2.clone(), target.clone());
            toast_undo(&ui2, &format!("Removed {}", target.display()), move || {
                let b = back.clone();
                save(|c| c.never_duck.push(b));
                rebuild(&ui3);
            });
            rebuild(&ui2);
        });
        row.add_suffix(&rm);
        never.add(&row);
    }
    page.add(&never);

    // ---- per-app levels
    let levels = adw::PreferencesGroup::builder()
        .title("Per-app levels")
        .description("An app here ducks to its own level instead of the shared one. Needs a Duck to value above 0.")
        .build();
    let candidates: Vec<_> = live
        .iter()
        .map(|i| i.identity())
        .filter(|id| !config.app_levels.iter().any(|a| id.matches_exactly(&a.source)))
        .collect();
    let labels: Vec<String> = candidates.iter().map(display_name).collect();
    {
        let (ui2, ids) = (ui.clone(), candidates.clone());
        levels.set_header_suffix(Some(&add_menu(
            "Add a playing app",
            &labels,
            "No other apps are playing",
            move |i| {
                let id = &ids[i];
                let source = configured_source_from_identity(&display_name(id), id);
                save(|c| c.app_levels.push(AppLevel { source, percent: 50 }));
                rebuild(&ui2);
            },
        )));
    }
    if config.app_levels.is_empty() {
        levels.add(&empty_row("No apps yet. Add a playing app with +."));
    }
    for entry in &config.app_levels {
        let t2 = entry.source.clone();
        let row = spin(
            &glib::markup_escape_text(&entry.source.display()),
            "Volume while ducked (%)",
            0.0,
            100.0,
            5.0,
            0,
            f64::from(entry.percent),
            move |v| {
                let t = t2.clone();
                save(|c| {
                    if let Some(a) = c.app_levels.iter_mut().find(|a| a.source == t) {
                        a.percent = v as i32;
                    }
                })
            },
        );
        let rm = icon_button("user-trash-symbolic", &format!("Remove the level for {}", entry.source.display()));
        let (ui2, entry) = (ui.clone(), entry.clone());
        rm.connect_clicked(move |_| {
            let t = entry.source.clone();
            save(|c| c.app_levels.retain(|a| a.source != t));
            let (ui3, back) = (ui2.clone(), entry.clone());
            toast_undo(&ui2, &format!("Removed the level for {}", entry.source.display()), move || {
                let b = back.clone();
                save(|c| c.app_levels.push(b));
                rebuild(&ui3);
            });
            rebuild(&ui2);
        });
        row.add_suffix(&rm);
        levels.add(&row);
    }
    page.add(&levels);
    page.upcast()
}
