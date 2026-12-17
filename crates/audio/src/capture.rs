//! A PipeWire capture stream on its own thread, publishing frame counts and an
//! energy estimate (RMS of the latest buffer) through atomics.

use anyhow::{anyhow, bail, Result};
use pipeduck_core::graph::{Capture, CaptureTarget};
use pipeduck_core::vad::EnergySource;
use pipewire as pw;
use pw::{properties::properties, spa};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use std::time::Duration;

#[derive(Default)]
struct Meter {
    frames: AtomicU64,
    energy_bits: AtomicU64,
}

pub struct PwCapture {
    meter: Arc<Meter>,
    stop: Option<pw::channel::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
    dead: Arc<AtomicBool>,
}

impl EnergySource for PwCapture {
    fn frames(&self) -> u64 {
        self.meter.frames.load(Ordering::Relaxed)
    }
    fn energy(&self) -> f64 {
        f64::from_bits(self.meter.energy_bits.load(Ordering::Relaxed))
    }
}

impl Capture for PwCapture {
    fn audio_seen(&self) -> bool {
        !self.dead.load(Ordering::Relaxed) && self.meter.frames.load(Ordering::Relaxed) > 0
    }
    fn stop(&mut self) {
        if let Some(tx) = self.stop.take() {
            let _ = tx.send(());
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for PwCapture {
    fn drop(&mut self) {
        self.stop();
    }
}

struct Data {
    meter: Arc<Meter>,
    channels: u32,
}

fn run(
    target: CaptureTarget,
    meter: Arc<Meter>,
    dead: Arc<AtomicBool>,
    ready: mpsc::Sender<Result<(), String>>,
    rx: pw::channel::Receiver<()>,
) {
    let result = (|| -> Result<(), String> {
        let mainloop = pw::main_loop::MainLoopRc::new(None).map_err(|e| e.to_string())?;
        let context = pw::context::ContextRc::new(&mainloop, None).map_err(|e| e.to_string())?;
        let core = context.connect_rc(None).map_err(|e| format!("could not connect to PipeWire: {e}"))?;

        let mut props = properties! {
            *pw::keys::MEDIA_TYPE => "Audio",
            *pw::keys::MEDIA_CATEGORY => "Capture",
            *pw::keys::MEDIA_ROLE => "Communication",
            *pw::keys::NODE_NAME => "pipeduck-vad",
            *pw::keys::NODE_DONT_RECONNECT => "true",
        };
        // A call stream is only measured while it plays, so it stays passive. A
        // microphone must not be passive: a passive stream never wakes an idle
        // (suspended) microphone, so the level stayed empty outside calls.
        if target.sink_monitor {
            props.insert("node.passive", "true");
        }
        // Do not fall back to another device if the target vanishes: that would
        // silently measure the wrong audio.
        props.insert("node.dont-fallback", "true");
        props.insert("node.autoconnect", "true");
        let target_id = target.object_serial.clone().or_else(|| target.node_name.clone());
        if let Some(t) = &target_id {
            props.insert("target.object", t.clone());
        }
        if target.sink_monitor {
            props.insert(*pw::keys::STREAM_CAPTURE_SINK, "true");
        }

        let stream = pw::stream::StreamBox::new(&core, "pipeduck-vad", props).map_err(|e| e.to_string())?;
        let dead_state = dead.clone();
        let _listener = stream
            .add_local_listener_with_user_data(Data { meter, channels: 2 })
            .state_changed(move |_, _, _old, new| {
                if let pw::stream::StreamState::Error(_) = new {
                    dead_state.store(true, Ordering::Relaxed);
                }
            })
            .param_changed(|_, d, id, param| {
                let Some(param) = param else { return };
                if id != spa::param::ParamType::Format.as_raw() {
                    return;
                }
                let mut info = spa::param::audio::AudioInfoRaw::default();
                if info.parse(param).is_ok() && info.channels() > 0 {
                    d.channels = info.channels();
                }
            })
            .process(|stream, d| {
                let Some(mut buffer) = stream.dequeue_buffer() else { return };
                let datas = buffer.datas_mut();
                let Some(data) = datas.first_mut() else { return };
                let size = data.chunk().size() as usize;
                let Some(bytes) = data.data() else { return };
                let n = (size / 4).min(bytes.len() / 4);
                if n == 0 {
                    return;
                }
                let mut sum = 0.0f64;
                for i in 0..n {
                    let s =
                        f32::from_le_bytes([bytes[i * 4], bytes[i * 4 + 1], bytes[i * 4 + 2], bytes[i * 4 + 3]]) as f64;
                    sum += s * s;
                }
                let rms = (sum / n as f64).sqrt();
                d.meter.energy_bits.store(rms.to_bits(), Ordering::Relaxed);
                d.meter.frames.fetch_add((n as u64) / d.channels.max(1) as u64, Ordering::Relaxed);
            })
            .register()
            .map_err(|e| e.to_string())?;

        let mut info = spa::param::audio::AudioInfoRaw::new();
        info.set_format(spa::param::audio::AudioFormat::F32LE);
        let obj = spa::pod::Object {
            type_: spa::utils::SpaTypes::ObjectParamFormat.as_raw(),
            id: spa::param::ParamType::EnumFormat.as_raw(),
            properties: info.into(),
        };
        let bytes: Vec<u8> = spa::pod::serialize::PodSerializer::serialize(
            std::io::Cursor::new(Vec::new()),
            &spa::pod::Value::Object(obj),
        )
        .map_err(|e| format!("{e:?}"))?
        .0
        .into_inner();
        let mut params = [spa::pod::Pod::from_bytes(&bytes).ok_or("bad format pod")?];
        stream
            .connect(
                spa::utils::Direction::Input,
                None,
                pw::stream::StreamFlags::AUTOCONNECT
                    | pw::stream::StreamFlags::MAP_BUFFERS
                    | pw::stream::StreamFlags::RT_PROCESS,
                &mut params,
            )
            .map_err(|e| format!("could not connect the capture stream: {e}"))?;

        let quit = mainloop.clone();
        let _rx = rx.attach(mainloop.loop_(), move |_| quit.quit());
        let _ = ready.send(Ok(()));
        mainloop.run();
        Ok(())
    })();
    if let Err(e) = result {
        dead.store(true, Ordering::Relaxed);
        let _ = ready.send(Err(e));
    }
}

pub fn start(target: &CaptureTarget) -> Result<Box<dyn Capture>> {
    if target.node_name.is_none() && target.object_serial.is_none() {
        bail!("capture target has no node name or serial");
    }
    pw::init();
    let meter = Arc::new(Meter::default());
    let dead = Arc::new(AtomicBool::new(false));
    let (ready_tx, ready_rx) = mpsc::channel();
    let (stop_tx, stop_rx) = pw::channel::channel::<()>();
    let (t, m, d) = (target.clone(), meter.clone(), dead.clone());
    let thread = std::thread::Builder::new()
        .name("pipeduck-capture".into())
        .spawn(move || run(t, m, d, ready_tx, stop_rx))
        .map_err(|e| anyhow!("could not spawn the capture thread: {e}"))?;
    match ready_rx.recv_timeout(Duration::from_secs(3)) {
        Ok(Ok(())) => Ok(Box::new(PwCapture { meter, stop: Some(stop_tx), thread: Some(thread), dead })),
        Ok(Err(e)) => {
            let _ = thread.join();
            bail!(e)
        }
        Err(_) => bail!("timed out starting the capture stream"),
    }
}
