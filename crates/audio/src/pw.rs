//! PipeWire graph access: a registry mirror (nodes, ports, links) and the
//! operations PipeDuck performs on it (virtual sink, links). Everything runs on
//! one dedicated thread; callers talk to it through a channel, and reads come
//! from the mirrored state, so none of it blocks the control tick.

use anyhow::{anyhow, bail, Result};
use pipeduck_core::graph::{Direction, Link, Port, VirtualSink};
use pipewire as pw;
use pw::proxy::ProxyT;
use pw::{link::Link as PwLink, node::Node, properties::properties, types::ObjectType};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

#[derive(Default)]
struct Mirror {
    nodes: HashMap<u32, String>,
    ports: HashMap<u32, PortRec>,
    links: HashMap<u32, Link>,
}

#[derive(Clone)]
struct PortRec {
    node_id: u32,
    name: String,
    direction: Direction,
    channel: String,
}

struct Shared {
    mirror: Mutex<Mirror>,
    connected: AtomicBool,
    revision: AtomicU64,
    stopping: AtomicBool,
}

enum Cmd {
    CreateSink { name: String, reply: mpsc::Sender<Result<u32, String>> },
    CreateLink { output: u32, input: u32, reply: mpsc::Sender<Result<u32, String>> },
    Destroy { handle: u32 },
    DestroyGlobal { id: u32 },
}

pub struct PwGraph {
    shared: Arc<Shared>,
    tx: Mutex<Option<pw::channel::Sender<Cmd>>>,
    thread: Mutex<Option<std::thread::JoinHandle<()>>>,
    next_handle: AtomicU64,
}

fn parse_direction(s: &str) -> Direction {
    if s == "in" {
        Direction::Input
    } else {
        Direction::Output
    }
}

/// One connection's lifetime: runs the loop until the connection is lost or told to quit.
fn run_connection(shared: Arc<Shared>, publish_tx: &Mutex<Option<pw::channel::Sender<Cmd>>>) -> Result<(), String> {
    let mainloop = pw::main_loop::MainLoopRc::new(None).map_err(|e| e.to_string())?;
    let context = pw::context::ContextRc::new(&mainloop, None).map_err(|e| e.to_string())?;
    let core = context.connect_rc(None).map_err(|e| format!("could not connect to PipeWire: {e}"))?;
    let registry = core.get_registry_rc().map_err(|e| e.to_string())?;

    {
        let mut m = shared.mirror.lock().unwrap_or_else(|e| e.into_inner());
        *m = Mirror::default();
    }

    let s_add = shared.clone();
    let s_rem = shared.clone();
    let _reg = registry
        .add_listener_local()
        .global(move |g| {
            let Some(p) = g.props else { return };
            let mut m = s_add.mirror.lock().unwrap_or_else(|e| e.into_inner());
            match g.type_ {
                ObjectType::Node => {
                    m.nodes.insert(g.id, p.get("node.name").unwrap_or("").to_string());
                }
                ObjectType::Port => {
                    m.ports.insert(
                        g.id,
                        PortRec {
                            node_id: p.get("node.id").and_then(|s| s.parse().ok()).unwrap_or(0),
                            name: p.get("port.name").unwrap_or("").to_string(),
                            direction: parse_direction(p.get("port.direction").unwrap_or("")),
                            channel: p.get("audio.channel").unwrap_or("").to_string(),
                        },
                    );
                }
                ObjectType::Link => {
                    let get = |k: &str| p.get(k).and_then(|s| s.parse::<u32>().ok());
                    if let (Some(o), Some(i)) = (get("link.output.port"), get("link.input.port")) {
                        m.links.insert(g.id, Link { id: g.id, output_port: o, input_port: i });
                    }
                }
                _ => return,
            }
            drop(m);
            s_add.revision.fetch_add(1, Ordering::SeqCst);
        })
        .global_remove(move |id| {
            let mut m = s_rem.mirror.lock().unwrap_or_else(|e| e.into_inner());
            m.nodes.remove(&id);
            m.ports.remove(&id);
            m.links.remove(&id);
            drop(m);
            s_rem.revision.fetch_add(1, Ordering::SeqCst);
        })
        .register();

    // Detect a lost connection (PipeWire restart).
    let loop_quit = mainloop.clone();
    let s_err = shared.clone();
    let _core_listener = core
        .add_listener_local()
        .error(move |id, _seq, res, msg| {
            if id == pw::core::PW_ID_CORE && res == -32 {
                log::warn!("PipeWire connection lost: {msg}");
                s_err.connected.store(false, Ordering::SeqCst);
                loop_quit.quit();
            }
        })
        .register();

    let objects: Rc<RefCell<HashMap<u32, Box<dyn ProxyT>>>> = Rc::default();
    let next = Rc::new(RefCell::new(1u32));
    let (tx, rx) = pw::channel::channel::<Cmd>();
    *publish_tx.lock().unwrap_or_else(|e| e.into_inner()) = Some(tx);

    let core_c = core.clone();
    let registry_c = registry.clone();
    let objects_c = objects.clone();
    let quit_c = mainloop.clone();
    let shared_c = shared.clone();
    let _rx = rx.attach(mainloop.loop_(), move |cmd| {
        if shared_c.stopping.load(Ordering::SeqCst) {
            quit_c.quit();
            return;
        }
        match cmd {
            Cmd::CreateSink { name, reply } => {
                let created = core_c.create_object::<Node>(
                    "adapter",
                    &properties! {
                        "factory.name" => "support.null-audio-sink",
                        "node.name" => name.as_str(),
                        "node.description" => "PipeDuck virtual ducking sink",
                        "media.class" => "Audio/Sink",
                        "audio.position" => "FL,FR",
                        "node.passive" => "true",
                        "priority.driver" => "1",
                        "priority.session" => "1",
                    },
                );
                match created {
                    Ok(node) => {
                        let handle = {
                            let mut n = next.borrow_mut();
                            let h = *n;
                            *n += 1;
                            h
                        };
                        objects_c.borrow_mut().insert(handle, Box::new(node));
                        let _ = reply.send(Ok(handle));
                    }
                    Err(e) => {
                        let _ = reply.send(Err(format!("failed to create the virtual sink: {e}")));
                    }
                }
            }
            Cmd::CreateLink { output, input, reply } => {
                let created = core_c.create_object::<PwLink>(
                    "link-factory",
                    &properties! {
                        "link.output.port" => output.to_string(),
                        "link.input.port" => input.to_string(),
                    },
                );
                match created {
                    Ok(link) => {
                        let handle = {
                            let mut n = next.borrow_mut();
                            let h = *n;
                            *n += 1;
                            h
                        };
                        objects_c.borrow_mut().insert(handle, Box::new(link));
                        let _ = reply.send(Ok(handle));
                    }
                    Err(e) => {
                        let _ = reply.send(Err(format!("failed to create the link: {e}")));
                    }
                }
            }
            Cmd::Destroy { handle } => {
                // Dropping our proxy removes the object we created.
                objects_c.borrow_mut().remove(&handle);
                let _ = core_c.sync(0);
            }
            Cmd::DestroyGlobal { id } => {
                let _ = registry_c.destroy_global(id);
                let _ = core_c.sync(0);
            }
        }
    });

    shared.connected.store(true, Ordering::SeqCst);
    mainloop.run();
    // Objects still owned here are removed with the connection.
    *publish_tx.lock().unwrap_or_else(|e| e.into_inner()) = None;
    shared.connected.store(false, Ordering::SeqCst);
    Ok(())
}

impl PwGraph {
    pub fn new() -> Arc<PwGraph> {
        pw::init();
        let shared = Arc::new(Shared {
            mirror: Mutex::new(Mirror::default()),
            connected: AtomicBool::new(false),
            revision: AtomicU64::new(0),
            stopping: AtomicBool::new(false),
        });
        let graph = Arc::new(PwGraph {
            shared: shared.clone(),
            tx: Mutex::new(None),
            thread: Mutex::new(None),
            next_handle: AtomicU64::new(1),
        });
        let weak = Arc::downgrade(&graph);
        let handle = std::thread::Builder::new()
            .name("pipeduck-pipewire".into())
            .spawn(move || {
                let mut backoff = Duration::from_millis(500);
                while !shared.stopping.load(Ordering::SeqCst) {
                    let Some(graph) = weak.upgrade() else { return };
                    // Pass the sender slot without keeping the graph alive across the run.
                    let slot: *const Mutex<Option<pw::channel::Sender<Cmd>>> = &graph.tx;
                    drop(graph);
                    // SAFETY: the graph outlives this thread: Drop joins it.
                    let result = run_connection(shared.clone(), unsafe { &*slot });
                    if let Err(e) = result {
                        log::debug!("pipewire connection failed: {e}");
                    }
                    if shared.stopping.load(Ordering::SeqCst) {
                        break;
                    }
                    std::thread::sleep(backoff);
                    backoff = (backoff * 2).min(Duration::from_secs(5));
                }
            })
            .expect("spawn pipewire thread");
        *graph.thread.lock().unwrap_or_else(|e| e.into_inner()) = Some(handle);
        // Wait briefly for the first registry snapshot.
        let deadline = std::time::Instant::now() + Duration::from_millis(1500);
        while !graph.connected() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        std::thread::sleep(Duration::from_millis(60));
        graph
    }

    pub fn connected(&self) -> bool {
        self.shared.connected.load(Ordering::SeqCst)
    }

    pub fn revision(&self) -> u64 {
        self.shared.revision.load(Ordering::SeqCst)
    }

    fn send(&self, cmd: Cmd) -> Result<()> {
        let guard = self.tx.lock().unwrap_or_else(|e| e.into_inner());
        let tx = guard.as_ref().ok_or_else(|| anyhow!("PipeWire is unavailable"))?;
        tx.send(cmd).map_err(|_| anyhow!("PipeWire is unavailable"))
    }

    fn request(&self, make: impl FnOnce(mpsc::Sender<Result<u32, String>>) -> Cmd) -> Result<u32> {
        let (tx, rx) = mpsc::channel();
        self.send(make(tx))?;
        match rx.recv_timeout(Duration::from_secs(3)) {
            Ok(Ok(handle)) => Ok(handle),
            Ok(Err(e)) => bail!(e),
            Err(_) => bail!("timed out waiting for PipeWire"),
        }
    }

    pub fn ports(&self) -> Result<Vec<Port>> {
        if !self.connected() {
            bail!("PipeWire is unavailable");
        }
        let m = self.shared.mirror.lock().unwrap_or_else(|e| e.into_inner());
        Ok(m.ports
            .iter()
            .map(|(id, p)| Port {
                id: *id,
                node_id: p.node_id,
                node_name: m.nodes.get(&p.node_id).cloned().unwrap_or_default(),
                name: p.name.clone(),
                direction: p.direction,
                channel: p.channel.clone(),
            })
            .collect())
    }

    pub fn links(&self) -> Result<Vec<Link>> {
        if !self.connected() {
            bail!("PipeWire is unavailable");
        }
        Ok(self.shared.mirror.lock().unwrap_or_else(|e| e.into_inner()).links.values().copied().collect())
    }

    pub fn create_link(&self, output: u32, input: u32) -> Result<()> {
        let _handle = self.request(|reply| Cmd::CreateLink { output, input, reply })?;
        // The proxy stays owned by the PipeWire thread; the link lives until the
        // connection closes or `remove_link` destroys it.
        Ok(())
    }

    pub fn remove_link(&self, id: u32) -> Result<()> {
        self.send(Cmd::DestroyGlobal { id })
    }

    pub fn create_virtual_sink(self: &Arc<Self>, name: &str) -> Result<Box<dyn VirtualSink>> {
        let handle = self.request(|reply| Cmd::CreateSink { name: name.to_string(), reply })?;
        let _ = self.next_handle.fetch_add(1, Ordering::Relaxed);
        Ok(Box::new(PwSink { graph: self.clone(), name: name.to_string(), handle: Some(handle) }))
    }
}

impl Drop for PwGraph {
    fn drop(&mut self) {
        self.shared.stopping.store(true, Ordering::SeqCst);
        // Wake the loop so it notices.
        if let Some(tx) = self.tx.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            let _ = tx.send(Cmd::Destroy { handle: 0 });
        }
        if let Some(h) = self.thread.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = h.join();
        }
    }
}

struct PwSink {
    graph: Arc<PwGraph>,
    name: String,
    handle: Option<u32>,
}

impl VirtualSink for PwSink {
    fn name(&self) -> &str {
        &self.name
    }
    fn destroy(&mut self) -> Result<()> {
        if let Some(handle) = self.handle.take() {
            self.graph.send(Cmd::Destroy { handle })?;
        }
        Ok(())
    }
    fn abandon(&mut self) {
        // Keep the proxy (and so the node) alive for the life of the process.
        self.handle = None;
    }
}
