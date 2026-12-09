//! The StatusNotifierItem tray icon and its menu.

use crate::controller::Controller;
use ksni::blocking::TrayMethods;
use ksni::menu::*;
use ksni::{Icon, MenuItem, ToolTip};
use pipeduck_core::config::{Config, Trigger};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

const SIZES: [(i32, &[u8], &[u8]); 6] = [
    (
        16,
        include_bytes!("../../../assets/icons/pixmap/pipeduck-16.argb"),
        include_bytes!("../../../assets/icons/pixmap/pipeduck-on-16.argb"),
    ),
    (
        22,
        include_bytes!("../../../assets/icons/pixmap/pipeduck-22.argb"),
        include_bytes!("../../../assets/icons/pixmap/pipeduck-on-22.argb"),
    ),
    (
        24,
        include_bytes!("../../../assets/icons/pixmap/pipeduck-24.argb"),
        include_bytes!("../../../assets/icons/pixmap/pipeduck-on-24.argb"),
    ),
    (
        32,
        include_bytes!("../../../assets/icons/pixmap/pipeduck-32.argb"),
        include_bytes!("../../../assets/icons/pixmap/pipeduck-on-32.argb"),
    ),
    (
        48,
        include_bytes!("../../../assets/icons/pixmap/pipeduck-48.argb"),
        include_bytes!("../../../assets/icons/pixmap/pipeduck-on-48.argb"),
    ),
    (
        64,
        include_bytes!("../../../assets/icons/pixmap/pipeduck-64.argb"),
        include_bytes!("../../../assets/icons/pixmap/pipeduck-on-64.argb"),
    ),
];

pub struct DuckTray {
    ctl: Arc<Controller>,
    quit: Arc<AtomicBool>,
}

impl DuckTray {
    fn locked(&self) -> bool {
        let s = self.ctl.live.snapshot();
        s.state.editing_locked(self.ctl.is_running(), self.ctl.quitting())
    }
}

impl ksni::Tray for DuckTray {
    fn id(&self) -> String {
        "pipeduck".into()
    }
    fn title(&self) -> String {
        format!("PipeDuck: {}", self.ctl.live.snapshot().state.label())
    }
    fn icon_name(&self) -> String {
        String::new()
    }
    fn icon_pixmap(&self) -> Vec<Icon> {
        let on = self.ctl.live.snapshot().state.visible();
        SIZES
            .iter()
            .map(|(size, off, onb)| Icon { width: *size, height: *size, data: if on { onb } else { off }.to_vec() })
            .collect()
    }
    fn tool_tip(&self) -> ToolTip {
        let s = self.ctl.live.snapshot();
        ToolTip { title: format!("PipeDuck: {}", s.state.label()), description: s.message, ..Default::default() }
    }
    fn activate(&mut self, _x: i32, _y: i32) {
        self.ctl.toggle();
    }
    fn menu(&self) -> Vec<MenuItem<Self>> {
        let snap = self.ctl.live.snapshot();
        let locked = self.locked();
        let config = Config::load().unwrap_or_default();
        let toggle_label = if self.ctl.is_running() { "Turn ducking off" } else { "Turn ducking on" };
        let mut items: Vec<MenuItem<Self>> = vec![
            StandardItem {
                label: format!("{} — {}", snap.state.label(), snap.message),
                enabled: false,
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
            StandardItem {
                label: "Open settings…".into(),
                activate: Box::new(|_: &mut Self| crate::ui::request_open()),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: toggle_label.into(),
                enabled: snap.state.can_toggle(self.ctl.quitting()),
                activate: Box::new(|t: &mut Self| t.ctl.toggle()),
                ..Default::default()
            }
            .into(),
        ];
        let triggers = [Trigger::Call, Trigger::Mic, Trigger::Both];
        items.push(
            SubMenu {
                label: "Trigger".into(),
                enabled: !locked,
                submenu: vec![RadioGroup {
                    selected: triggers.iter().position(|t| *t == config.settings.trigger).unwrap_or(0),
                    select: Box::new(move |_: &mut Self, i| {
                        let t = triggers[i];
                        if let Err(e) = Config::update(|c| c.settings.trigger = t) {
                            log::warn!("could not save trigger: {e:#}");
                        }
                    }),
                    options: vec![
                        RadioItem { label: "Call stream".into(), ..Default::default() },
                        RadioItem { label: "Microphone".into(), ..Default::default() },
                        RadioItem { label: "Call or microphone".into(), ..Default::default() },
                    ],
                }
                .into()],
                ..Default::default()
            }
            .into(),
        );
        if !config.profiles.is_empty() {
            let names: Vec<String> = config.profiles.keys().cloned().collect();
            let selected =
                config.active_profile.as_ref().and_then(|a| names.iter().position(|n| n == a)).unwrap_or(usize::MAX);
            let pick = names.clone();
            items.push(
                SubMenu {
                    label: "Profile".into(),
                    enabled: !locked,
                    submenu: vec![RadioGroup {
                        selected,
                        select: Box::new(move |_: &mut Self, i| {
                            if let Some(n) = pick.get(i) {
                                if let Err(e) = Config::update(|c| c.apply_profile(n)).and_then(|r| r) {
                                    log::warn!("could not apply profile: {e:#}");
                                }
                            }
                        }),
                        options: names.iter().map(|n| RadioItem { label: n.clone(), ..Default::default() }).collect(),
                    }
                    .into()],
                    ..Default::default()
                }
                .into(),
            );
        }
        items.push(MenuItem::Separator);
        items.push(
            StandardItem {
                label: "Quit".into(),
                activate: Box::new(|t: &mut Self| t.quit.store(true, Ordering::SeqCst)),
                ..Default::default()
            }
            .into(),
        );
        items
    }
}

/// Shows the tray; keeps it in sync with the engine state on a helper thread.
pub fn start(ctl: Arc<Controller>, quit: Arc<AtomicBool>) -> anyhow::Result<ksni::blocking::Handle<DuckTray>> {
    let handle = DuckTray { ctl: ctl.clone(), quit: quit.clone() }
        .spawn()
        .map_err(|e| anyhow::anyhow!("could not show the tray icon: {e}"))?;
    let h2 = handle.clone();
    std::thread::Builder::new().name("pipeduck-tray-sync".into()).spawn(move || {
        let mut last = u64::MAX;
        while !quit.load(Ordering::SeqCst) {
            let rev = ctl.live.snapshot().revision;
            if rev != last {
                last = rev;
                if h2.update(|_| {}).is_none() {
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(150));
        }
    })?;
    Ok(handle)
}
