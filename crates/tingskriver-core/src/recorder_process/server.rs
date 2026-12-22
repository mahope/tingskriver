//! The recorder's side: one process, one recording.
//!
//! [`Server::run`] serves every app that connects until the recording has
//! ended and been handed over. It does not need an app: when the last one
//! goes, the recording goes on, for at most [`Options::orphan_after`].

use std::collections::HashMap;
use std::fs::File;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use serde_json::Value;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time::Instant;

use super::control::CoreFuture;
use super::endpoint::{self, Listener, Stream};
use super::outbox::{saved_folder, Outbox};
use super::protocol::{self, ClientMessage, Command, ServerMessage};
use super::Active;
use crate::audio::recording_commands::{self, RecordingSnapshot};
use crate::database::manager::DatabaseManager;
use crate::host::{AppHost, HostHandle, ListenerId};

/// Time and levels go out this often.
const TICK: Duration = Duration::from_millis(100);
/// Messages waiting for one app. A window that hangs is disconnected when
/// this is full; it reconnects, and the recording never waits for it.
const QUEUE: usize = 1024;
/// A stop without an app that failed is tried again after this long (sooner
/// when `orphan_after` is shorter).
const STOP_AGAIN: Duration = Duration::from_secs(60);

#[derive(Clone, Debug)]
pub struct Options {
    pub state_dir: PathBuf,
    pub instance: String,
    pub version: String,
    /// Exit when no recording has been asked for within this time.
    pub idle_exit: Duration,
    /// After the end, how long a connected app gets to read the last messages.
    pub linger: Duration,
    /// Stop and save when no app has been connected for this long: nobody can
    /// see that the microphone is open.
    pub orphan_after: Duration,
    /// How long to wait for the previous recorder to exit.
    pub lock_wait: Duration,
}

impl Options {
    pub fn new(state_dir: PathBuf, instance: String) -> Options {
        Options {
            state_dir,
            instance,
            version: env!("CARGO_PKG_VERSION").to_string(),
            idle_exit: Duration::from_secs(30),
            linger: Duration::from_secs(2),
            orphan_after: Duration::from_secs(2 * 60 * 60),
            lock_wait: Duration::from_secs(5),
        }
    }
}

/// The recording itself: core in the recorder, synthetic sound in tests.
pub trait Engine: Send + Sync + 'static {
    fn start(&self, host: HostHandle, title: Option<String>) -> CoreFuture<()>;
    fn pause(&self, host: HostHandle) -> CoreFuture<()>;
    fn resume(&self, host: HostHandle) -> CoreFuture<()>;
    fn stop(&self, host: HostHandle) -> CoreFuture<()>;
    fn snapshot(&self) -> RecordingSnapshot;
}

/// [`Engine`] on the real sound devices.
pub struct CoreEngine;

impl Engine for CoreEngine {
    fn start(&self, host: HostHandle, title: Option<String>) -> CoreFuture<()> {
        Box::pin(recording_commands::start_recording_with_meeting_name(
            host, title,
        ))
    }

    fn pause(&self, host: HostHandle) -> CoreFuture<()> {
        Box::pin(recording_commands::pause_recording(host))
    }

    fn resume(&self, host: HostHandle) -> CoreFuture<()> {
        Box::pin(recording_commands::resume_recording(host))
    }

    fn stop(&self, host: HostHandle) -> CoreFuture<()> {
        Box::pin(super::control::stop_in_process(host))
    }

    fn snapshot(&self) -> RecordingSnapshot {
        recording_commands::recording_snapshot()
    }
}

#[derive(Default)]
struct HubState {
    clients: HashMap<usize, mpsc::Sender<ServerMessage>>,
    next_client: usize,
    /// When the last app went away (`None` while one is connected).
    alone_since: Option<Instant>,
    seq: u64,
    /// Sent again to an app that connects later, by event name.
    retained: Vec<ServerMessage>,
    snapshot: RecordingSnapshot,
}

/// An app that attaches later must hear these; the rest it can read from the
/// snapshot, or it no longer matters.
fn retained(event: &str) -> bool {
    is_device_event(event) || matches!(event, "recording-stopped" | "recording-interrupted")
}

/// The newest one replaces the others: it says what the microphone does now.
fn is_device_event(event: &str) -> bool {
    matches!(
        event,
        "mic-device-switched" | "mic-swap-failed" | "mic-recovery-exhausted"
    )
}

/// The recorder's `AppHost`: core's events go to the connected apps.
pub struct RecorderHost {
    inner: HostHandle,
    outbox: Outbox,
    instance: String,
    hub: Mutex<HubState>,
    ended: AtomicBool,
}

impl RecorderHost {
    fn hub(&self) -> MutexGuard<'_, HubState> {
        self.hub.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn publish(&self, snapshot: RecordingSnapshot) {
        let mut hub = self.hub();
        // Core still answers "recording" for a moment after the stop event.
        if self.ended.load(Ordering::SeqCst) {
            return;
        }
        hub.snapshot = snapshot.clone();
        send_all(&mut hub, &ServerMessage::Snapshot { snapshot });
    }

    /// Welcome an app and tell it what it missed, in one step, so no event
    /// falls between the two.
    fn join(&self, version: &str) -> (usize, mpsc::Receiver<ServerMessage>) {
        let (tx, rx) = mpsc::channel(QUEUE);
        let mut hub = self.hub();
        let _ = tx.try_send(ServerMessage::Welcome {
            protocol: protocol::PROTOCOL,
            version: version.to_string(),
            snapshot: hub.snapshot.clone(),
        });
        for message in &hub.retained {
            let _ = tx.try_send(message.clone());
        }
        let id = hub.next_client;
        hub.next_client += 1;
        hub.clients.insert(id, tx);
        hub.alone_since = None;
        (id, rx)
    }

    fn leave(&self, id: usize) {
        let mut hub = self.hub();
        hub.clients.remove(&id);
        note_alone(&mut hub);
    }

    fn respond(&self, client: usize, id: u64, result: Result<(), String>) {
        if let Some(tx) = self.hub().clients.get(&client) {
            let _ = tx.try_send(ServerMessage::Response {
                id,
                error: result.err(),
            });
        }
    }
}

fn note_alone(hub: &mut HubState) {
    if hub.clients.is_empty() && hub.alone_since.is_none() {
        hub.alone_since = Some(Instant::now());
    }
}

fn send_all(hub: &mut HubState, message: &ServerMessage) {
    hub.clients
        .retain(|_, tx| tx.try_send(message.clone()).is_ok());
    note_alone(hub);
}

impl AppHost for RecorderHost {
    fn emit_json(&self, event: &str, payload_json: &str) -> Result<(), String> {
        let payload: Value = serde_json::from_str(payload_json).map_err(|e| e.to_string())?;
        let ended = event == "recording-stopped";
        if ended && saved_folder(&payload).is_some() {
            // Before anyone hears of it: Windows may be logging off.
            if let Err(e) = self.outbox.store(&self.instance, &payload) {
                log::error!("Recorder: could not note the finished recording: {e}");
            }
        }
        let mut hub = self.hub();
        hub.seq += 1;
        let message = ServerMessage::Event {
            seq: hub.seq,
            event: event.to_string(),
            payload,
        };
        if ended {
            self.ended.store(true, Ordering::SeqCst);
            hub.snapshot = RecordingSnapshot::default();
        }
        if retained(event) {
            hub.retained.retain(|old| match old {
                ServerMessage::Event { event: name, .. } => {
                    name != event && !(is_device_event(name) && is_device_event(event))
                }
                _ => false,
            });
            hub.retained.push(message.clone());
        }
        send_all(&mut hub, &message);
        Ok(())
    }

    fn database(&self) -> Option<DatabaseManager> {
        None
    }

    fn app_data_dir(&self) -> Result<PathBuf, String> {
        self.inner.app_data_dir()
    }

    fn listen(&self, event: &str, handler: Box<dyn Fn(&str) + Send + Sync>) -> ListenerId {
        self.inner.listen(event, handler)
    }

    fn unlisten(&self, id: ListenerId) {
        self.inner.unlisten(id);
    }

    fn read_setting(&self, store: &str, key: &str) -> Result<Option<Value>, String> {
        self.inner.read_setting(store, key)
    }

    fn write_setting(&self, store: &str, key: &str, value: Value) -> Result<(), String> {
        self.inner.write_setting(store, key, value)
    }

    /// The app does it: FFmpeg and the user's messages are there.
    fn encodes_recordings(&self) -> bool {
        false
    }
}

struct Shared {
    options: Options,
    host: Arc<RecorderHost>,
    engine: Arc<dyn Engine>,
    started: AtomicBool,
    quit: AtomicBool,
    /// Requests being carried out.
    busy: AtomicUsize,
}

pub struct Server {
    shared: Arc<Shared>,
    listener: Listener,
    active: Active,
    /// Held while the process lives, so there is one recorder per user.
    _lock: File,
}

impl Server {
    /// Become the recorder of this user: take the lock, listen, and say where.
    /// `inner` reads the settings and knows the data folder.
    pub async fn bind(
        options: Options,
        inner: HostHandle,
        engine: Arc<dyn Engine>,
    ) -> std::io::Result<Server> {
        let lock = {
            let (dir, wait) = (options.state_dir.clone(), options.lock_wait);
            tokio::task::spawn_blocking(move || take_lock(&dir, wait))
                .await
                .map_err(std::io::Error::other)??
        };
        let name = endpoint::name(&options.state_dir, &options.instance);
        let listener = Listener::bind(&name)?;
        let active = Active {
            protocol: protocol::PROTOCOL,
            version: options.version.clone(),
            pid: std::process::id(),
            endpoint: name,
            instance: options.instance.clone(),
        };
        active.save(&options.state_dir)?;
        let host = Arc::new(RecorderHost {
            inner,
            outbox: Outbox::new(&options.state_dir),
            instance: options.instance.clone(),
            hub: Mutex::new(HubState {
                alone_since: Some(Instant::now()),
                ..HubState::default()
            }),
            ended: AtomicBool::new(false),
        });
        Ok(Server {
            shared: Arc::new(Shared {
                options,
                host,
                engine,
                started: AtomicBool::new(false),
                quit: AtomicBool::new(false),
                busy: AtomicUsize::new(0),
            }),
            listener,
            active,
            _lock: lock,
        })
    }

    /// The host core records with; the power handler needs it too.
    pub fn host(&self) -> HostHandle {
        self.shared.host.clone()
    }

    /// Serve until the recording has ended and been handed over. While
    /// `keep` is true the process stays anyway (a notice waits for resume).
    pub async fn run(self, keep: impl Fn() -> bool + Send) {
        let Server {
            shared,
            mut listener,
            active,
            _lock,
        } = self;
        let writers: Arc<Mutex<Vec<JoinHandle<()>>>> = Arc::default();
        let accept = {
            let (shared, writers) = (shared.clone(), writers.clone());
            tokio::spawn(async move {
                loop {
                    match listener.accept().await {
                        Ok(stream) => {
                            tokio::spawn(connection(shared.clone(), stream, writers.clone()));
                        }
                        Err(e) => {
                            log::warn!("Recorder: a connection failed: {e}");
                            tokio::time::sleep(TICK).await;
                        }
                    }
                }
            })
        };
        let begun = Instant::now();
        let mut ended_at = None;
        let mut stop_tried: Option<Instant> = None;
        let mut tick = tokio::time::interval(TICK);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tick.tick().await;
            if shared.host.ended.load(Ordering::SeqCst) {
                let ended_at = *ended_at.get_or_insert_with(Instant::now);
                let quit = shared.quit.load(Ordering::SeqCst);
                let read = shared.host.hub().clients.is_empty()
                    || ended_at.elapsed() >= shared.options.linger;
                if shared.busy.load(Ordering::SeqCst) == 0 && (quit || (read && !keep())) {
                    break;
                }
                continue;
            }
            shared.host.publish(shared.engine.snapshot());
            if !shared.started.load(Ordering::SeqCst) {
                if shared.quit.load(Ordering::SeqCst) || begun.elapsed() >= shared.options.idle_exit
                {
                    break;
                }
                continue;
            }
            let alone = shared.host.hub().alone_since;
            let orphan_after = shared.options.orphan_after;
            let try_stop = shared.busy.load(Ordering::SeqCst) == 0
                && stop_tried.is_none_or(|t| t.elapsed() >= STOP_AGAIN.min(orphan_after));
            if try_stop && alone.is_some_and(|t| t.elapsed() >= orphan_after) {
                stop_tried = Some(Instant::now());
                log::warn!("Recorder: no app for a long time; stopping and saving");
                spawn_stop(&shared);
            }
        }
        accept.abort();
        active.remove(&shared.options.state_dir);
        shared.host.hub().clients.clear();
        // Let the last answers reach the apps.
        let writers = std::mem::take(&mut *writers.lock().unwrap_or_else(|e| e.into_inner()));
        let _ = tokio::time::timeout(Duration::from_secs(1), async {
            for writer in writers {
                let _ = writer.await;
            }
        })
        .await;
        log::info!("Recorder: done");
    }
}

fn spawn_stop(shared: &Arc<Shared>) {
    let shared = shared.clone();
    shared.busy.fetch_add(1, Ordering::SeqCst);
    tokio::spawn(async move {
        if let Err(e) = shared.engine.stop(shared.host.clone()).await {
            log::error!("Recorder: the recording could not be stopped: {e}");
        }
        shared.busy.fetch_sub(1, Ordering::SeqCst);
    });
}

#[allow(clippy::disallowed_methods)] // On a blocking thread.
fn take_lock(state_dir: &std::path::Path, wait: Duration) -> std::io::Result<File> {
    super::create_state_dir(state_dir)?;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(state_dir.join(super::LOCK_FILE))?;
    let begun = std::time::Instant::now();
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(std::fs::TryLockError::Error(e)) => return Err(e),
            Err(std::fs::TryLockError::WouldBlock) if begun.elapsed() >= wait => {
                return Err(std::io::Error::other("another recorder runs"));
            }
            Err(std::fs::TryLockError::WouldBlock) => {
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }
}

async fn connection(shared: Arc<Shared>, stream: Stream, writers: Arc<Mutex<Vec<JoinHandle<()>>>>) {
    let (mut reader, mut writer) = tokio::io::split(stream);
    let hello =
        tokio::time::timeout(Duration::from_secs(5), protocol::read_frame(&mut reader)).await;
    let Ok(Ok(ClientMessage::Hello { protocol, version })) = hello else {
        return;
    };
    if !protocol::supported(protocol) {
        log::warn!("Recorder: app {version} speaks the unsupported protocol {protocol}");
        return;
    }
    log::info!("Recorder: app {version} connected (protocol {protocol})");
    let (client, mut messages) = shared.host.join(&shared.options.version);
    let (sending_ends, mut sending_ended) = oneshot::channel::<()>();
    let sending = tokio::spawn(async move {
        let _ends = sending_ends;
        while let Some(message) = messages.recv().await {
            if protocol::write_frame(&mut writer, &message).await.is_err() {
                break;
            }
        }
    });
    {
        let mut writers = writers.lock().unwrap_or_else(|e| e.into_inner());
        writers.retain(|w| !w.is_finished());
        writers.push(sending);
    }
    loop {
        let message = tokio::select! {
            message = protocol::read_frame::<_, ClientMessage>(&mut reader) => message,
            // The app fell behind and was dropped. Close the connection, so
            // it notices and connects again.
            _ = &mut sending_ended => break,
        };
        let Ok(message) = message else { break };
        if let ClientMessage::Request { id, command } = message {
            // On its own task: levels and events go on while a stop drains.
            let shared = shared.clone();
            shared.busy.fetch_add(1, Ordering::SeqCst);
            tokio::spawn(async move {
                let result = execute(&shared, command).await;
                // The state before the answer: a Stop right after Start must
                // find the app knowing that it records.
                shared.host.publish(shared.engine.snapshot());
                shared.host.respond(client, id, result);
                shared.busy.fetch_sub(1, Ordering::SeqCst);
            });
        }
    }
    shared.host.leave(client);
    log::info!("Recorder: app {version} disconnected");
}

async fn execute(shared: &Arc<Shared>, command: Command) -> Result<(), String> {
    let host = shared.host.clone();
    match command {
        Command::Start { title } => {
            if shared.started.swap(true, Ordering::SeqCst) {
                return Err("Recording already in progress".into());
            }
            log::info!("Recorder: start");
            let result = shared.engine.start(host, title).await;
            if result.is_err() {
                // One recording per process: the next try gets a new one.
                shared.host.ended.store(true, Ordering::SeqCst);
            }
            result
        }
        Command::Pause => shared.engine.pause(host).await,
        Command::Resume => shared.engine.resume(host).await,
        Command::Stop => {
            log::info!("Recorder: stop");
            shared.engine.stop(host).await
        }
        Command::Quit => {
            let recording =
                shared.started.load(Ordering::SeqCst) && !shared.host.ended.load(Ordering::SeqCst);
            if recording {
                return Err("Recording already in progress".into());
            }
            shared.quit.store(true, Ordering::SeqCst);
            Ok(())
        }
        Command::Unknown => Err("Unknown command".into()),
    }
}
