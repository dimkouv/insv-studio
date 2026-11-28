//! Real-time playback: a producer thread renders the mix a little ahead into
//! a lock-free ring that the device's render callback drains. The frames the
//! callback has played are the playback clock that video follows.

use std::{
    cell::UnsafeCell,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, Sender},
    },
    thread::JoinHandle,
    time::Duration,
};

use anyhow::{Context, Result};

#[cfg(target_os = "macos")]
use crate::audiotoolbox::Unit;
#[cfg(not(target_os = "macos"))]
use crate::ffmpeg::Unit;
use crate::{
    CHANNELS,
    camera::CameraAudio,
    mix::{Program, Renderer},
};

/// Ring capacity in samples (≈170 ms of stereo).
const RING: usize = 16384;
/// How far ahead of the device the producer renders, in frames (≈60 ms).
const AHEAD: usize = 2880;
const CHUNK: usize = 480;

/// Single-producer single-consumer ring of samples.
pub(crate) struct Ring {
    data: Box<[UnsafeCell<f32>]>,
    /// Monotonic sample counters.
    read: AtomicUsize,
    write: AtomicUsize,
}

// SAFETY: the producer only writes slots between `write` and `read + RING`,
// the consumer only reads slots between `read` and `write`.
unsafe impl Sync for Ring {}

impl Ring {
    fn new() -> Self {
        Self { data: (0..RING).map(|_| UnsafeCell::new(0.0)).collect(), read: AtomicUsize::new(0), write: AtomicUsize::new(0) }
    }

    fn len(&self) -> usize {
        self.write.load(Ordering::Acquire) - self.read.load(Ordering::Acquire)
    }

    fn push(&self, samples: &[f32]) {
        let w = self.write.load(Ordering::Relaxed);
        for (i, &s) in samples.iter().enumerate() {
            // SAFETY: the caller checked there is room; see `Sync`.
            unsafe { *self.data[(w + i) % RING].get() = s };
        }
        self.write.store(w + samples.len(), Ordering::Release);
    }

    /// Pops up to `out.len()` samples; returns how many.
    pub(crate) fn pop(&self, out: &mut [f32]) -> usize {
        let r = self.read.load(Ordering::Relaxed);
        let n = (self.write.load(Ordering::Acquire) - r).min(out.len());
        for (i, o) in out[..n].iter_mut().enumerate() {
            // SAFETY: see `Sync`.
            *o = unsafe { *self.data[(r + i) % RING].get() };
        }
        self.read.store(r + n, Ordering::Release);
        n
    }

    /// Only while the consumer is stopped.
    fn clear(&self) {
        self.read.store(self.write.load(Ordering::Acquire), Ordering::Release);
    }
}

pub(crate) struct Shared {
    pub(crate) ring: Ring,
    /// Frames handed to the device since `base`.
    pub(crate) played: AtomicI64,
    /// Program position of the first frame played after the last start.
    base: AtomicI64,
    /// Frames handed to the device but not yet audible (device buffering),
    /// where the backend can measure it.
    pub(crate) latency: AtomicI64,
    running: AtomicBool,
}

enum Command {
    Play { program: Arc<Program>, from: i64 },
    Update(Arc<Program>),
    Stop,
}

/// Plays mix programs on the default output device.
pub struct Output {
    shared: Arc<Shared>,
    commands: Option<Sender<Command>>,
    thread: Option<JoinHandle<()>>,
}

impl Output {
    pub fn new(camera: Option<Arc<CameraAudio>>) -> Result<Self> {
        let shared = Arc::new(Shared {
            ring: Ring::new(),
            played: AtomicI64::new(0),
            base: AtomicI64::new(0),
            latency: AtomicI64::new(0),
            running: AtomicBool::new(false),
        });
        let unit = Unit::new(&shared)?;
        let (tx, rx) = mpsc::channel();
        let thread = {
            let shared = shared.clone();
            std::thread::Builder::new().name("insv-audio".into()).spawn(move || produce(unit, shared, rx, camera)).context("spawning audio thread")?
        };
        Ok(Self { shared, commands: Some(tx), thread: Some(thread) })
    }

    fn send(&self, c: Command) {
        if let Some(tx) = &self.commands {
            let _ = tx.send(c);
        }
    }

    /// Starts playing `program` from frame `from`.
    pub fn play(&self, program: Arc<Program>, from: i64) {
        self.shared.running.store(false, Ordering::Release);
        self.send(Command::Play { program, from });
    }

    /// Swaps the program (e.g. a volume change) without interrupting playback.
    pub fn update(&self, program: Arc<Program>) {
        self.send(Command::Update(program));
    }

    pub fn stop(&self) {
        self.shared.running.store(false, Ordering::Release);
        self.send(Command::Stop);
    }

    /// The program frame being heard now, once playback has started.
    pub fn position(&self) -> Option<i64> {
        self.shared.running.load(Ordering::Acquire).then(|| {
            let audible = self.shared.played.load(Ordering::Acquire) - self.shared.latency.load(Ordering::Acquire);
            self.shared.base.load(Ordering::Acquire) + audible.max(0)
        })
    }
}

impl Drop for Output {
    fn drop(&mut self) {
        self.commands = None;
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn produce(unit: Unit, shared: Arc<Shared>, commands: Receiver<Command>, camera: Option<Arc<CameraAudio>>) {
    let mut renderer: Option<Renderer> = None;
    let mut pos = 0i64;
    let mut active = false;
    let mut chunk = vec![0f32; CHUNK * CHANNELS as usize];
    let mut reported = false;
    loop {
        let command = if active {
            match commands.recv_timeout(Duration::from_millis(4)) {
                Ok(c) => Some(c),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => return,
            }
        } else {
            match commands.recv() {
                Ok(c) => Some(c),
                Err(_) => return,
            }
        };
        match command {
            Some(Command::Play { program, from }) => {
                unit.stop();
                shared.ring.clear();
                match &mut renderer {
                    Some(r) => {
                        r.set_program(program);
                        r.reset();
                    }
                    None => renderer = Some(Renderer::new(program, camera.clone())),
                }
                pos = from;
                shared.played.store(0, Ordering::Release);
                shared.base.store(from, Ordering::Release);
                active = true;
                reported = false;
                fill(&shared, renderer.as_mut().unwrap(), &mut pos, &mut chunk, &mut reported);
                shared.running.store(true, Ordering::Release);
                unit.start();
            }
            Some(Command::Update(program)) => {
                if let Some(r) = &mut renderer {
                    r.set_program(program);
                }
            }
            Some(Command::Stop) => {
                unit.stop();
                active = false;
            }
            None => {}
        }
        if active && let Some(r) = &mut renderer {
            fill(&shared, r, &mut pos, &mut chunk, &mut reported);
        }
    }
}

/// Renders until the ring holds [`AHEAD`] frames.
fn fill(shared: &Shared, renderer: &mut Renderer, pos: &mut i64, chunk: &mut [f32], reported: &mut bool) {
    while shared.ring.len() / (CHANNELS as usize) < AHEAD {
        if let Err(e) = renderer.render(*pos, chunk) {
            if !*reported {
                eprintln!("audio: {e:#}");
                *reported = true;
            }
            chunk.fill(0.0);
        }
        shared.ring.push(chunk);
        *pos += CHUNK as i64;
    }
}
