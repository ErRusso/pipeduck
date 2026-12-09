//! Owns the engine worker thread and the state the tray and window observe.

use anyhow::Result;
use pipeduck_core::config::Config;
use pipeduck_core::engine::{run_until_stopped, RoutingOptions, RunContext, SettingsStore};
use pipeduck_core::graph::Graph;
use pipeduck_core::live::{DuckEvent, Live, RunState};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub struct Controller {
    graph: Arc<dyn Graph>,
    pub live: Live,
    settings: SettingsStore,
    stop: Mutex<Arc<AtomicBool>>,
    running: Arc<AtomicBool>,
    quitting: AtomicBool,
    last_toggle: Mutex<Option<Instant>>,
}

impl Controller {
    pub fn new(graph: Arc<dyn Graph>) -> Result<Arc<Controller>> {
        let config = Config::load()?;
        Ok(Arc::new(Controller {
            graph,
            live: Live::default(),
            settings: SettingsStore::new(config.settings),
            stop: Mutex::new(Arc::new(AtomicBool::new(false))),
            running: Arc::new(AtomicBool::new(false)),
            quitting: AtomicBool::new(false),
            last_toggle: Mutex::new(None),
        }))
    }

    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }

    pub fn quitting(&self) -> bool {
        self.quitting.load(Ordering::SeqCst)
    }

    pub fn start(self: &Arc<Self>) {
        if self.quitting() || self.running.swap(true, Ordering::SeqCst) {
            return;
        }
        let stop = Arc::new(AtomicBool::new(false));
        *self.stop.lock().unwrap_or_else(|e| e.into_inner()) = stop.clone();
        {
            let mut s = self.live.lock();
            s.state = RunState::Starting;
            s.message = "Starting".into();
            s.revision += 1;
        }
        let me = self.clone();
        std::thread::Builder::new()
            .name("pipeduck-engine".into())
            .spawn(move || {
                let load = || Config::load();
                let ctx = RunContext {
                    stop: &stop,
                    settings: &me.settings,
                    reload_config: true,
                    graph: me.graph.clone(),
                    options: RoutingOptions::default(),
                    load_config: &load,
                };
                let live = me.live.clone();
                let result = run_until_stopped(&ctx, &mut |e: DuckEvent| {
                    if let DuckEvent::RestoreFailed(m) = &e {
                        crate::ui::notify("PipeDuck could not restore your audio", m);
                    }
                    live.apply(&e);
                });
                {
                    let mut s = live.lock();
                    match &result {
                        Ok(()) => s.worker_stopped(),
                        Err(m) => s.worker_failed(m),
                    }
                    s.revision += 1;
                }
                me.running.store(false, Ordering::SeqCst);
            })
            .expect("spawn engine thread");
    }

    /// Asks the worker to stop; returns immediately. The state shows Stopping
    /// until the worker has restored everything.
    pub fn stop(&self) {
        if !self.is_running() {
            return;
        }
        self.stop.lock().unwrap_or_else(|e| e.into_inner()).store(true, Ordering::SeqCst);
        let mut s = self.live.lock();
        s.state = RunState::Stopping;
        s.message = "Stopping".into();
        s.revision += 1;
    }

    /// Toggle with a debounce so a double activation cannot flip twice.
    pub fn toggle(self: &Arc<Self>) {
        {
            let mut last = self.last_toggle.lock().unwrap_or_else(|e| e.into_inner());
            if last.is_some_and(|t| t.elapsed() < Duration::from_millis(400)) {
                return;
            }
            *last = Some(Instant::now());
        }
        let state = self.live.snapshot().state;
        if !state.can_toggle(self.quitting()) {
            return;
        }
        if self.is_running() {
            self.stop();
        } else {
            self.start();
        }
    }

    /// Stops the worker and waits (bounded) for cleanup to finish.
    pub fn shutdown(&self) -> bool {
        self.quitting.store(true, Ordering::SeqCst);
        self.stop();
        let deadline = Instant::now() + Duration::from_secs(8);
        while self.is_running() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        !self.is_running()
    }
}
