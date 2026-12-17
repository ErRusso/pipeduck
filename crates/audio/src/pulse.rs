//! libpulse (through pipewire-pulse): an event-driven cache of sinks, sources
//! and playback streams, plus the few operations PipeDuck needs.
//!
//! Operations wait for the server's answer, so a rejected move or volume change
//! is reported instead of being mistaken for success. The cache is only ever
//! replaced by a *complete* query: a failed list never publishes a partial or
//! empty snapshot.

use anyhow::{anyhow, bail, Result};
use libpulse_binding as pulse;
use pipeduck_core::graph::{Sink, SinkInput, Source};
use pipeduck_core::identity::Props;
use pulse::callbacks::ListResult;
use pulse::context::subscribe::{Facility, InterestMaskSet};
use pulse::context::{Context, FlagSet, State};
use pulse::mainloop::threaded::Mainloop;
use pulse::proplist::Proplist;
use pulse::volume::{ChannelVolumes, Volume};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

const KEYS: &[&str] = &[
    "application.name",
    "application.process.binary",
    "application.process.id",
    "application.id",
    "media.name",
    "media.role",
    "media.class",
    "node.name",
    "node.description",
    "device.description",
    "object.serial",
];

const DIRTY_SERVER: u32 = 1;
const DIRTY_SINKS: u32 = 2;
const DIRTY_SOURCES: u32 = 4;
const DIRTY_INPUTS: u32 = 8;
const DIRTY_ALL: u32 = DIRTY_SERVER | DIRTY_SINKS | DIRTY_SOURCES | DIRTY_INPUTS;

#[derive(Default, Clone)]
struct Snapshot {
    sinks: Vec<Sink>,
    sources: Vec<Source>,
    inputs: Vec<SinkInput>,
    default_sink: String,
    default_source: String,
}

struct Conn {
    // Field order matters: fields drop in declaration order, and the context
    // must be released before the mainloop it was created on.
    context: Context,
    mainloop: Mainloop,
}

impl Drop for Conn {
    fn drop(&mut self) {
        // Detach the callbacks and disconnect under the mainloop lock, then stop
        // the mainloop thread, so the context is never freed while the loop can
        // still dispatch into it. The fields then drop context first.
        self.mainloop.lock();
        self.context.set_state_callback(None);
        self.context.set_subscribe_callback(None);
        self.context.disconnect();
        self.mainloop.unlock();
        self.mainloop.stop();
    }
}

// All access to `Conn` is serialized by `Shared::conn` and, for libpulse itself,
// by the threaded mainloop lock, which is exactly libpulse's threading contract.
unsafe impl Send for Conn {}

struct Shared {
    conn: Mutex<Option<Conn>>,
    snapshot: Mutex<Snapshot>,
    populated: AtomicBool,
    revision: AtomicU64,
    stopping: AtomicBool,
    dirty: Mutex<u32>,
    wake: Condvar,
    /// Outstanding list queries of the current refresh round.
    pending: AtomicUsize,
    round_failed: AtomicBool,
}

impl Shared {
    fn mark_dirty(&self, bits: u32) {
        *self.dirty.lock().unwrap_or_else(|e| e.into_inner()) |= bits;
        self.wake.notify_all();
    }
}

pub struct Pulse {
    shared: Arc<Shared>,
    supervisor: Mutex<Option<std::thread::JoinHandle<()>>>,
}

fn connect() -> Result<Conn> {
    let mut proplist = Proplist::new().ok_or_else(|| anyhow!("could not allocate a proplist"))?;
    let _ = proplist.set_str(pulse::proplist::properties::APPLICATION_NAME, "pipeduck");
    let mainloop = Mainloop::new().ok_or_else(|| anyhow!("could not create the libpulse mainloop"))?;
    let context = Context::new_with_proplist(&mainloop, "pipeduck", &proplist)
        .ok_or_else(|| anyhow!("could not create the libpulse context"))?;
    // From here on every exit path tears down through `Conn::drop`.
    let mut conn = Conn { context, mainloop };
    conn.mainloop.start().map_err(|e| anyhow!("could not start the libpulse mainloop: {e}"))?;
    conn.mainloop.lock();
    // Never autospawn a PulseAudio daemon: PipeWire's pulse server is expected.
    let connected = conn.context.connect(None, FlagSet::NOAUTOSPAWN, None);
    conn.mainloop.unlock();
    connected.map_err(|e| anyhow!("could not connect to the PulseAudio server: {e}"))?;
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        conn.mainloop.lock();
        let state = conn.context.get_state();
        conn.mainloop.unlock();
        match state {
            State::Ready => break,
            State::Failed | State::Terminated => bail!("the PulseAudio server refused the connection"),
            _ => {}
        }
        if Instant::now() >= deadline {
            bail!("timed out connecting to the PulseAudio server");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    Ok(conn)
}

fn props_from(list: &Proplist) -> Props {
    let mut map = Props::new();
    for key in KEYS {
        if let Some(v) = list.get_str(key) {
            map.insert((*key).to_string(), v);
        }
    }
    map
}

impl Conn {
    fn healthy(&mut self) -> bool {
        self.mainloop.lock();
        let state = self.context.get_state();
        self.mainloop.unlock();
        state == State::Ready
    }

    fn subscribe(&mut self, shared: &Arc<Shared>) {
        let s = shared.clone();
        self.mainloop.lock();
        self.context.set_subscribe_callback(Some(Box::new(move |facility, _op, _index| {
            let bits = match facility {
                Some(Facility::Server) => DIRTY_SERVER,
                Some(Facility::Sink) => DIRTY_SINKS,
                Some(Facility::Source) => DIRTY_SOURCES,
                Some(Facility::SinkInput) => DIRTY_INPUTS,
                _ => 0,
            };
            if bits != 0 {
                s.mark_dirty(bits);
            }
        })));
        let mask =
            InterestMaskSet::SERVER | InterestMaskSet::SINK | InterestMaskSet::SOURCE | InterestMaskSet::SINK_INPUT;
        let _ = self.context.subscribe(mask, |_| {});
        self.mainloop.unlock();
    }

    /// Queues list queries for the given facilities. Results land in the shared
    /// snapshot only when a query completes successfully.
    fn refresh(&mut self, shared: &Arc<Shared>, bits: u32) {
        self.mainloop.lock();
        let introspect = self.context.introspect();
        let finish = |s: &Arc<Shared>| {
            if s.pending.fetch_sub(1, Ordering::SeqCst) == 1 {
                if !s.round_failed.swap(false, Ordering::SeqCst) {
                    s.populated.store(true, Ordering::SeqCst);
                } else {
                    // Retry the round shortly; keep serving the previous snapshot.
                    s.mark_dirty(DIRTY_ALL);
                }
            }
        };
        if bits & DIRTY_SERVER != 0 {
            shared.pending.fetch_add(1, Ordering::SeqCst);
            let s = shared.clone();
            let _ = introspect.get_server_info(move |info| {
                {
                    let mut snap = s.snapshot.lock().unwrap_or_else(|e| e.into_inner());
                    snap.default_sink = info.default_sink_name.as_deref().unwrap_or("").to_string();
                    snap.default_source = info.default_source_name.as_deref().unwrap_or("").to_string();
                }
                s.revision.fetch_add(1, Ordering::SeqCst);
                finish(&s);
            });
        }
        if bits & DIRTY_SINKS != 0 {
            shared.pending.fetch_add(1, Ordering::SeqCst);
            let s = shared.clone();
            let mut acc: Vec<Sink> = Vec::new();
            let _ = introspect.get_sink_info_list(move |r| match r {
                ListResult::Item(i) => acc.push(Sink {
                    index: i.index,
                    name: i.name.as_deref().unwrap_or("").to_string(),
                    description: i.description.as_deref().unwrap_or("").to_string(),
                }),
                ListResult::End => {
                    s.snapshot.lock().unwrap_or_else(|e| e.into_inner()).sinks = std::mem::take(&mut acc);
                    s.revision.fetch_add(1, Ordering::SeqCst);
                    finish(&s);
                }
                ListResult::Error => {
                    s.round_failed.store(true, Ordering::SeqCst);
                    finish(&s);
                }
            });
        }
        if bits & DIRTY_SOURCES != 0 {
            shared.pending.fetch_add(1, Ordering::SeqCst);
            let s = shared.clone();
            let mut acc: Vec<Source> = Vec::new();
            let _ = introspect.get_source_info_list(move |r| match r {
                ListResult::Item(i) => acc.push(Source {
                    index: i.index,
                    name: i.name.as_deref().unwrap_or("").to_string(),
                    description: i.description.as_deref().unwrap_or("").to_string(),
                    is_monitor: i.monitor_of_sink.is_some(),
                    props: props_from(&i.proplist),
                }),
                ListResult::End => {
                    s.snapshot.lock().unwrap_or_else(|e| e.into_inner()).sources = std::mem::take(&mut acc);
                    s.revision.fetch_add(1, Ordering::SeqCst);
                    finish(&s);
                }
                ListResult::Error => {
                    s.round_failed.store(true, Ordering::SeqCst);
                    finish(&s);
                }
            });
        }
        if bits & DIRTY_INPUTS != 0 {
            shared.pending.fetch_add(1, Ordering::SeqCst);
            let s = shared.clone();
            let mut acc: Vec<SinkInput> = Vec::new();
            let _ = introspect.get_sink_input_info_list(move |r| match r {
                ListResult::Item(i) => {
                    let avg = i.volume.avg().0;
                    acc.push(SinkInput {
                        index: i.index,
                        sink: i.sink,
                        props: props_from(&i.proplist),
                        volume_centi: if i.has_volume {
                            Some((f64::from(avg) / f64::from(Volume::NORMAL.0) * 10000.0).round() as u32)
                        } else {
                            None
                        },
                        channels: i.volume.len(),
                    })
                }
                ListResult::End => {
                    s.snapshot.lock().unwrap_or_else(|e| e.into_inner()).inputs = std::mem::take(&mut acc);
                    s.revision.fetch_add(1, Ordering::SeqCst);
                    finish(&s);
                }
                ListResult::Error => {
                    s.round_failed.store(true, Ordering::SeqCst);
                    finish(&s);
                }
            });
        }
        self.mainloop.unlock();
    }
}

fn supervise(shared: Arc<Shared>) {
    let mut backoff = Duration::from_millis(500);
    while !shared.stopping.load(Ordering::SeqCst) {
        // (Re)connect when there is no healthy connection.
        let needs_connect = {
            let mut guard = shared.conn.lock().unwrap_or_else(|e| e.into_inner());
            let healthy = guard.as_mut().map(|c| c.healthy()).unwrap_or(false);
            if !healthy {
                shared.populated.store(false, Ordering::SeqCst);
                *guard = None;
            }
            !healthy
        };
        if needs_connect {
            match connect() {
                Ok(mut conn) => {
                    conn.subscribe(&shared);
                    shared.pending.store(0, Ordering::SeqCst);
                    shared.round_failed.store(false, Ordering::SeqCst);
                    *shared.conn.lock().unwrap_or_else(|e| e.into_inner()) = Some(conn);
                    shared.mark_dirty(DIRTY_ALL);
                    backoff = Duration::from_millis(500);
                }
                Err(e) => {
                    log::debug!("pulse connect failed: {e:#}");
                    let guard = shared.dirty.lock().unwrap_or_else(|e| e.into_inner());
                    let _ = shared.wake.wait_timeout(guard, backoff);
                    backoff = (backoff * 2).min(Duration::from_secs(5));
                    continue;
                }
            }
        }
        // Wait for events (or poll connection health every half second).
        let bits = {
            let mut guard = shared.dirty.lock().unwrap_or_else(|e| e.into_inner());
            if *guard == 0 {
                guard =
                    shared.wake.wait_timeout(guard, Duration::from_millis(500)).unwrap_or_else(|e| e.into_inner()).0;
            }
            std::mem::take(&mut *guard)
        };
        if bits != 0 && !shared.stopping.load(Ordering::SeqCst) {
            if let Some(conn) = shared.conn.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
                conn.refresh(&shared, bits);
            }
        }
    }
}

impl Pulse {
    pub fn new() -> Arc<Pulse> {
        let shared = Arc::new(Shared {
            conn: Mutex::new(None),
            snapshot: Mutex::new(Snapshot::default()),
            populated: AtomicBool::new(false),
            revision: AtomicU64::new(0),
            stopping: AtomicBool::new(false),
            dirty: Mutex::new(0),
            wake: Condvar::new(),
            pending: AtomicUsize::new(0),
            round_failed: AtomicBool::new(false),
        });
        let s = shared.clone();
        let handle = std::thread::Builder::new()
            .name("pipeduck-pulse".into())
            .spawn(move || supervise(s))
            .expect("spawn pulse supervisor");
        let pulse = Arc::new(Pulse { shared, supervisor: Mutex::new(Some(handle)) });
        // Give a healthy server a moment to publish its first snapshot.
        pulse.wait_populated(Duration::from_millis(1500));
        pulse
    }

    pub fn wait_populated(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while !self.shared.populated.load(Ordering::SeqCst) {
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        true
    }

    pub fn available(&self) -> bool {
        self.shared.populated.load(Ordering::SeqCst)
    }

    pub fn revision(&self) -> u64 {
        self.shared.revision.load(Ordering::SeqCst)
    }

    fn snap(&self) -> Result<Snapshot> {
        if !self.available() {
            bail!("the PulseAudio server is unavailable");
        }
        Ok(self.shared.snapshot.lock().unwrap_or_else(|e| e.into_inner()).clone())
    }

    pub fn default_sink(&self) -> Result<String> {
        Ok(self.snap()?.default_sink)
    }
    pub fn default_source(&self) -> Result<String> {
        Ok(self.snap()?.default_source)
    }
    pub fn sinks(&self) -> Result<Vec<Sink>> {
        Ok(self.snap()?.sinks)
    }
    pub fn sources(&self) -> Result<Vec<Source>> {
        Ok(self.snap()?.sources)
    }
    pub fn sink_inputs(&self) -> Result<Vec<SinkInput>> {
        Ok(self.snap()?.inputs)
    }

    /// Runs a server operation and waits for its verdict.
    fn operation(&self, what: &str, queue: impl FnOnce(&mut Context, Box<dyn FnMut(bool) + 'static>)) -> Result<()> {
        let (tx, rx) = mpsc::channel::<bool>();
        {
            let mut guard = self.shared.conn.lock().unwrap_or_else(|e| e.into_inner());
            let conn = guard.as_mut().ok_or_else(|| anyhow!("the PulseAudio server is unavailable"))?;
            conn.mainloop.lock();
            if conn.context.get_state() != State::Ready {
                conn.mainloop.unlock();
                bail!("the PulseAudio server is unavailable");
            }
            queue(
                &mut conn.context,
                Box::new(move |ok| {
                    let _ = tx.send(ok);
                }),
            );
            conn.mainloop.unlock();
        }
        match rx.recv_timeout(Duration::from_millis(1000)) {
            Ok(true) => Ok(()),
            Ok(false) => bail!("the PulseAudio server rejected {what}"),
            Err(_) => bail!("timed out waiting for the PulseAudio server ({what})"),
        }
    }

    pub fn set_default_sink(&self, name: &str) -> Result<()> {
        let name = name.to_string();
        self.operation("set-default-sink", move |ctx, cb| {
            let _ = ctx.set_default_sink(&name, cb);
        })
    }

    pub fn move_sink_input_to_index(&self, input: u32, sink_index: u32) -> Result<()> {
        self.operation("move-sink-input", move |ctx, cb| {
            let _ = ctx.introspect().move_sink_input_by_index(input, sink_index, Some(cb));
        })
    }

    pub fn move_sink_input(&self, input: u32, sink_name: &str) -> Result<()> {
        let index = self
            .sinks()?
            .into_iter()
            .find(|s| s.name == sink_name)
            .map(|s| s.index)
            .ok_or_else(|| anyhow!("sink {sink_name} not found"))?;
        self.move_sink_input_to_index(input, index)
    }

    pub fn set_sink_input_volume(&self, input: u32, channels: u8, percent: f64) -> Result<()> {
        let percent = percent.clamp(0.0, 150.0);
        let raw = (percent / 100.0 * f64::from(Volume::NORMAL.0)).round() as u32;
        let mut volumes = ChannelVolumes::default();
        volumes.set(channels.max(1), Volume(raw));
        self.operation("set-sink-input-volume", move |ctx, cb| {
            let _ = ctx.introspect().set_sink_input_volume(input, &volumes, Some(cb));
        })
    }

    pub fn set_source_volume(&self, source_name: &str, percent: f64) -> Result<()> {
        let percent = percent.clamp(0.0, 150.0);
        let raw = (percent / 100.0 * f64::from(Volume::NORMAL.0)).round() as u32;
        let mut volumes = ChannelVolumes::default();
        // The virtual sink is stereo; a one-channel volume is rejected or mismatched.
        volumes.set(2, Volume(raw));
        let name = source_name.to_string();
        self.operation("set-source-volume", move |ctx, cb| {
            let _ = ctx.introspect().set_source_volume_by_name(&name, &volumes, Some(cb));
        })
    }
}

impl Drop for Pulse {
    fn drop(&mut self) {
        self.shared.stopping.store(true, Ordering::SeqCst);
        self.shared.wake.notify_all();
        if let Some(h) = self.supervisor.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = h.join();
        }
        // `Conn::drop` disconnects and stops the mainloop before freeing it.
        let conn = self.shared.conn.lock().unwrap_or_else(|e| e.into_inner()).take();
        drop(conn);
    }
}
