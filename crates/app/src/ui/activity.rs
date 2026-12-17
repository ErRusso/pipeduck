//! Activity tab: totals for this session and a log of ducks and problems.

use adw::prelude::*;
use gtk::glib;
use pipeduck_core::live::{HistoryKind, LiveSnapshot};
use std::cell::{Cell, RefCell};

pub struct Refs {
    stack: gtk::Stack,
    summary: adw::ActionRow,
    history: adw::PreferencesGroup,
    rows: RefCell<Vec<gtk::Widget>>,
    revision: Cell<u64>,
}

pub fn build() -> (gtk::Widget, Refs) {
    let page = adw::PreferencesPage::new();
    let totals = adw::PreferencesGroup::builder().title("This session").build();
    let summary = adw::ActionRow::builder().title("Ducks").subtitle("0 ducks, 0 s ducked").build();
    totals.add(&summary);
    page.add(&totals);
    let history = adw::PreferencesGroup::builder().title("Recent activity").build();
    page.add(&history);

    let empty = adw::StatusPage::builder()
        .icon_name("document-open-recent-symbolic")
        .title("Nothing yet")
        .description("Ducks and problems show up here.")
        .build();
    let stack = gtk::Stack::new();
    stack.add_named(&page, Some("list"));
    stack.add_named(&empty, Some("empty"));
    stack.set_visible_child_name("empty");
    let refs =
        Refs { stack: stack.clone(), summary, history, rows: RefCell::new(Vec::new()), revision: Cell::new(u64::MAX) };
    (stack.upcast(), refs)
}

pub fn refresh(r: &Refs, snap: &LiveSnapshot) {
    r.summary.set_subtitle(&format!("{} duck(s), {} s ducked", snap.duck_count, snap.ducked_now().as_secs()));
    let has_content = !snap.history.is_empty() || snap.duck_count > 0;
    r.stack.set_visible_child_name(if has_content { "list" } else { "empty" });
    if snap.revision == r.revision.get() {
        return;
    }
    r.revision.set(snap.revision);
    for row in r.rows.borrow_mut().drain(..) {
        r.history.remove(&row);
    }
    for e in snap.history.iter().rev().take(30) {
        let t = chrono_free::Hms::from(e.at);
        let (mark, icon) = match e.kind {
            HistoryKind::Ducked => ("Ducked", "go-down-symbolic"),
            HistoryKind::Released => ("Released", "go-up-symbolic"),
            HistoryKind::Problem => ("Problem", "dialog-warning-symbolic"),
            _ => ("Info", "dialog-information-symbolic"),
        };
        let row = adw::ActionRow::builder()
            .title(glib::markup_escape_text(&e.text))
            .subtitle(format!("{mark} · {t}"))
            .build();
        let img = gtk::Image::from_icon_name(icon);
        row.add_prefix(&img);
        r.history.add(&row);
        r.rows.borrow_mut().push(row.upcast());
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
