//! The app's side: find the running recorder, or start one, and follow it.
//!
//! Core's events arrive here and go on to the app's own host, so everything
//! that listens for a recording works as if it ran in this process.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use serde_json::{json, Value};
use tokio::sync::{mpsc, oneshot};

use super::control::CoreFuture;
use super::endpoint::{self, Stream};
use super::launch::Launcher;
use super::outbox::Outbox;
use super::protocol::{self, ClientMessage, Command, ServerMessage};
use super::Active;
use crate::audio::recording_commands::RecordingSnapshot;
use crate::host::{HostExt, HostHandle};

/// Emitted when this app has found a recording that already ran.
pub const ATTACHED_EVENT: &str = "recording-attached";
/// The `reason` of `recording-stopped` when the recorder died. The audio is
/// on disk and shows up as an interrupted recording.
pub const LOST_REASON: &str = "recorder-lost";

const GONE: &str = "The recorder does not answer";
/// How long a new recorder gets to answer (antivirus checks a new program).
const LAUNCH_WAIT: Duration = Duration::from_secs(10);
const CONNECT_WAIT: Duration = Duration::from_secs(3);
/// How long a lost connection is tried again before the recorder is given up.
const RECONNECT_WAIT: Duration = Duration::from_secs(3);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StartError {
    /// The recorder answered: this recording cannot start.
    Refused(String),
    /// There is no recorder to ask.
    Unavailable(String),
}

type Pending = HashMap<u64, oneshot::Sender<Result<(), String>>>;

struct Connection {
    id: u64,
    requests: mpsc::UnboundedSender<ClientMessage>,
    pending: Pending,
}

#[derive(Default)]
struct State {
    connection: Option<Connection>,
    next_id: u64,
    snapshot: RecordingSnapshot,
    /// The recorder last talked to and the newest event it sent.
    instance: String,
    seq: u64,
    /// Folders whose end the app has heard of.
    delivered: HashSet<String>,
}

struct Inner {
    state_dir: PathBuf,
    launcher: Option<Launcher>,
    state: Mutex<State>,
    /// One start at a time, and one attach at a time.
    starting: tokio::sync::Mutex<()>,
    attaching: tokio::sync::Mutex<()>,
}

#[derive(Clone)]
pub struct RemoteRecorder {
    inner: Arc<Inner>,
}

impl RemoteRecorder {
    /// `launcher` is `None` when this copy of the app has no recorder; one
    /// that already runs is still found.
    pub fn new(state_dir: PathBuf, launcher: Option<Launcher>) -> RemoteRecorder {
        RemoteRecorder {
            inner: Arc::new(Inner {
                state_dir,
                launcher,
                state: Mutex::default(),
                starting: Default::default(),
                attaching: Default::default(),
            }),
        }
    }

    /// At startup: show the recording that still runs, and hand over those
    /// that ended while no app was there.
    pub async fn attach(&self, app: &HostHandle) {
        if let Err(e) = self.inner.attach(app).await {
            log::warn!("Recorder: could not attach: {e}");
        }
        self.inner.deliver_waiting(app).await;
    }

    pub fn is_recording(&self) -> bool {
        self.inner.state().snapshot.is_recording
    }

    /// Recording, and paused.
    pub(super) fn state(&self) -> (bool, bool) {
        let state = self.inner.state();
        (state.snapshot.is_recording, state.snapshot.is_paused)
    }

    /// The state the recorder last sent. Levels are the highest since the
    /// last call.
    pub fn snapshot(&self) -> RecordingSnapshot {
        let mut state = self.inner.state();
        let snapshot = state.snapshot.clone();
        state.snapshot.microphone_level = 0.0;
        state.snapshot.system_level = 0.0;
        snapshot
    }

    pub(super) async fn start(
        &self,
        app: &HostHandle,
        title: Option<String>,
    ) -> Result<(), StartError> {
        let _starting = self.inner.starting.lock().await;
        // A recorder from before a restart may still be running.
        if let Err(e) = self.inner.attach(app).await {
            log::warn!("Recorder: could not attach: {e}");
        }
        if self.is_recording() {
            return Err(StartError::Refused("Recording already in progress".into()));
        }
        // The next recording gets a new process, and with it the new version.
        if self.inner.state().connection.is_some() {
            let _ = self.inner.request(Command::Quit).await;
            self.inner
                .wait_until(CONNECT_WAIT, |state| state.connection.is_none())
                .await;
        }
        self.inner
            .launch(app)
            .await
            .map_err(StartError::Unavailable)?;
        self.inner
            .request(Command::Start { title })
            .await
            .map_err(StartError::Refused)
    }

    pub(super) async fn pause(&self) -> Result<(), String> {
        self.inner.request(Command::Pause).await
    }

    pub(super) async fn resume(&self) -> Result<(), String> {
        self.inner.request(Command::Resume).await
    }

    pub(super) async fn stop(&self) -> Result<(), String> {
        if !self.is_recording() {
            return Ok(());
        }
        self.inner.request(Command::Stop).await
    }

    /// The recording in `folder` is a meeting in the database now.
    pub async fn meeting_saved(&self, folder: String) {
        let outbox = Outbox::new(&self.inner.state_dir);
        let _ = tokio::task::spawn_blocking(move || outbox.remove(&folder)).await;
    }
}

impl Inner {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    async fn wait_until(&self, wait: Duration, done: impl Fn(&State) -> bool) -> bool {
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            if done(&self.state()) {
                return true;
            }
            if tokio::time::Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    async fn active(&self) -> Option<Active> {
        let dir = self.state_dir.clone();
        tokio::task::spawn_blocking(move || Active::load(&dir))
            .await
            .ok()
            .flatten()
    }

    async fn launch(self: &Arc<Self>, app: &HostHandle) -> Result<(), String> {
        let launcher = self.launcher.clone().ok_or("no recorder is installed")?;
        // Short: a Unix socket path has room for about 100 characters.
        let instance = uuid::Uuid::new_v4().simple().to_string()[..12].to_string();
        let name = instance.clone();
        let exited = tokio::task::spawn_blocking(move || launcher(&name))
            .await
            .map_err(|e| e.to_string())?
            .map_err(|e| e.to_string())?;
        let deadline = tokio::time::Instant::now() + LAUNCH_WAIT;
        loop {
            if self.active().await.is_some_and(|a| a.instance == instance) {
                return match self.attach(app).await? {
                    true => Ok(()),
                    false => Err("the new recorder cannot be reached".into()),
                };
            }
            if exited.load(Ordering::SeqCst) {
                return Err("the recorder exited at once".into());
            }
            if tokio::time::Instant::now() >= deadline {
                return Err("the recorder did not answer in time".into());
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Connect to the running recorder. `false`: there is none.
    async fn attach(self: &Arc<Self>, app: &HostHandle) -> Result<bool, String> {
        let _attaching = self.attaching.lock().await;
        if self.state().connection.is_some() {
            return Ok(true);
        }
        let Some(active) = self.active().await else {
            return Ok(false);
        };
        let connect = tokio::time::timeout(CONNECT_WAIT, endpoint::connect(&active.endpoint));
        let Ok(Ok(mut stream)) = connect.await else {
            // Left behind by a recorder that is gone.
            return Ok(false);
        };
        let welcome = tokio::time::timeout(CONNECT_WAIT, async {
            let hello = ClientMessage::Hello {
                protocol: protocol::PROTOCOL,
                version: env!("CARGO_PKG_VERSION").to_string(),
            };
            protocol::write_frame(&mut stream, &hello).await?;
            protocol::read_frame::<_, ServerMessage>(&mut stream).await
        })
        .await
        .map_err(|_| GONE.to_string())?
        .map_err(|e| e.to_string())?;
        let ServerMessage::Welcome {
            protocol,
            version,
            snapshot,
        } = welcome
        else {
            return Err("unexpected answer".into());
        };
        if !protocol::supported(protocol) {
            return Err(format!("recorder {version} speaks protocol {protocol}"));
        }
        log::info!(
            "Recorder: connected to version {version} (protocol {protocol}, recording: {})",
            snapshot.is_recording
        );
        let running = snapshot.is_recording;
        let (requests, outgoing) = mpsc::unbounded_channel();
        let id = {
            let mut state = self.state();
            state.next_id += 1;
            let id = state.next_id;
            if state.instance != active.instance {
                state.instance = active.instance;
                state.seq = 0;
            }
            state.snapshot = snapshot;
            state.connection = Some(Connection {
                id,
                requests,
                pending: Pending::new(),
            });
            id
        };
        if running {
            let _ = app.emit(ATTACHED_EVENT, json!({}));
            app.refresh_status_ui();
        }
        tokio::spawn(self.clone().follow(app.clone(), stream, outgoing, id));
        Ok(true)
    }

    /// Boxed, because following a connection may attach again.
    fn attach_again(self: Arc<Self>, app: HostHandle) -> CoreFuture<bool> {
        Box::pin(async move { self.attach(&app).await })
    }

    async fn request(&self, command: Command) -> Result<(), String> {
        let answer = {
            let mut state = self.state();
            state.next_id += 1;
            let id = state.next_id;
            let Some(connection) = state.connection.as_mut() else {
                return Err(GONE.into());
            };
            let (tx, rx) = oneshot::channel();
            connection.pending.insert(id, tx);
            if connection
                .requests
                .send(ClientMessage::Request { id, command })
                .is_err()
            {
                return Err(GONE.into());
            }
            rx
        };
        answer.await.unwrap_or_else(|_| Err(GONE.into()))
    }

    async fn follow(
        self: Arc<Self>,
        app: HostHandle,
        stream: Stream,
        mut outgoing: mpsc::UnboundedReceiver<ClientMessage>,
        id: u64,
    ) {
        let (mut reader, mut writer) = tokio::io::split(stream);
        let sending = tokio::spawn(async move {
            while let Some(message) = outgoing.recv().await {
                if protocol::write_frame(&mut writer, &message).await.is_err() {
                    break;
                }
            }
        });
        while let Ok(message) = protocol::read_frame::<_, ServerMessage>(&mut reader).await {
            self.on_message(&app, message);
        }
        sending.abort();
        let was_recording = {
            let mut state = self.state();
            // Dropping the connection answers the requests that still wait.
            if state.connection.as_ref().is_some_and(|c| c.id == id) {
                state.connection = None;
            }
            state.snapshot.is_recording
        };
        if was_recording {
            self.reconnect(&app).await;
        }
    }

    fn on_message(&self, app: &HostHandle, message: ServerMessage) {
        match message {
            ServerMessage::Snapshot { mut snapshot } => {
                let changed = {
                    let mut state = self.state();
                    let old = &state.snapshot;
                    let changed = (old.is_recording, old.is_paused)
                        != (snapshot.is_recording, snapshot.is_paused);
                    snapshot.microphone_level = snapshot.microphone_level.max(old.microphone_level);
                    snapshot.system_level = snapshot.system_level.max(old.system_level);
                    state.snapshot = snapshot;
                    changed
                };
                if changed {
                    app.refresh_status_ui();
                }
            }
            ServerMessage::Event {
                seq,
                event,
                payload,
            } => {
                {
                    let mut state = self.state();
                    // Sent again on a new connection.
                    if seq <= state.seq {
                        return;
                    }
                    state.seq = seq;
                }
                if event == "recording-stopped" {
                    self.state().snapshot = RecordingSnapshot::default();
                    self.deliver(app, payload);
                    app.refresh_status_ui();
                } else {
                    let _ = app.emit(&event, payload);
                }
            }
            ServerMessage::Response { id, error } => {
                let waiting = self
                    .state()
                    .connection
                    .as_mut()
                    .and_then(|c| c.pending.remove(&id));
                if let Some(waiting) = waiting {
                    let _ = waiting.send(error.map_or(Ok(()), Err));
                }
            }
            ServerMessage::Welcome { .. } | ServerMessage::Unknown => {}
        }
    }

    /// The connection broke during a recording: the recorder is busy, or gone.
    async fn reconnect(self: &Arc<Self>, app: &HostHandle) {
        let deadline = tokio::time::Instant::now() + RECONNECT_WAIT;
        while tokio::time::Instant::now() < deadline {
            if matches!(self.clone().attach_again(app.clone()).await, Ok(true)) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        self.state().snapshot = RecordingSnapshot::default();
        // It may have saved the recording before it went.
        if !self.deliver_waiting(app).await {
            log::error!("Recorder: gone during a recording; its audio can be recovered");
            let _ = app.emit("recording-stopped", json!({"reason": LOST_REASON}));
        }
        app.refresh_status_ui();
    }

    /// Returns whether there was one the app had not heard of.
    async fn deliver_waiting(&self, app: &HostHandle) -> bool {
        let outbox = Outbox::new(&self.state_dir);
        let waiting = tokio::task::spawn_blocking(move || outbox.waiting()).await;
        let mut any = false;
        for payload in waiting.unwrap_or_default() {
            any |= self.deliver(app, payload);
        }
        any
    }

    /// Tell the app that a recording has ended, once, and encode its audio.
    fn deliver(&self, app: &HostHandle, payload: Value) -> bool {
        let folder = payload
            .get("folder_path")
            .and_then(Value::as_str)
            .map(str::to_string);
        if let Some(folder) = &folder {
            if !self.state().delivered.insert(folder.clone()) {
                return false;
            }
        }
        let _ = app.emit("recording-stopped", payload);
        if let Some(folder) = folder.filter(|_| app.encodes_recordings()) {
            crate::audio::recording_saver::encode_in_background(app.clone(), folder.into());
        }
        true
    }
}
