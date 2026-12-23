//! The recorder process (#292) with real processes and synthetic sound: the
//! production capture and writer, no sound devices, no FFmpeg.
//!
//! The recorder and an app to kill are this test program started again with
//! [`ROLE`] set, see [`child_process`].

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tingskriver_core::audio::devices::{AudioDevice, DeviceType as DeviceKind};
use tingskriver_core::audio::finalize::{scan_raw_tracks, Source, SourceReader, RAW_DIR};
use tingskriver_core::audio::isolation::sine;
use tingskriver_core::audio::pipeline::AudioCapture;
use tingskriver_core::audio::recording_commands::RecordingSnapshot;
use tingskriver_core::audio::recording_state::{DeviceType, RecordingState};
use tingskriver_core::audio::recording_writer::{spawn_writer, LogObserver, WriterHandle};
use tingskriver_core::database::manager::DatabaseManager;
use tingskriver_core::host::{AppHost, HostExt, HostHandle, ListenerId};
use tingskriver_core::recorder_process::client::{ATTACHED_EVENT, LOST_REASON};
use tingskriver_core::recorder_process::control::{self, CoreFuture};
use tingskriver_core::recorder_process::endpoint::{self, Stream};
use tingskriver_core::recorder_process::launch::{spawn_detached, Launcher};
use tingskriver_core::recorder_process::server::{Engine, Options, Server};
use tingskriver_core::recorder_process::{state_dir, Active, RecordingControl, RemoteRecorder};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const ROLE: &str = "TINGSKRIVER_TEST_RECORDER_ROLE";
const DATA: &str = "TINGSKRIVER_TEST_RECORDER_DATA";
const INSTANCE: &str = "TINGSKRIVER_TEST_RECORDER_INSTANCE";
const RATE: u32 = 48_000;
const BLOCK: usize = 480;

/// An app: it keeps the events it gets and encodes nothing.
struct App {
    data: PathBuf,
    events: Mutex<Vec<(String, Value)>>,
    control: OnceLock<Arc<RecordingControl>>,
}

impl App {
    fn new(data: &Path, with_recorder: bool) -> Arc<App> {
        let app = Arc::new(App {
            data: data.to_path_buf(),
            events: Mutex::default(),
            control: OnceLock::new(),
        });
        if with_recorder {
            let data_dir = data.to_path_buf();
            let launcher: Launcher = Arc::new(move |instance| {
                let mut command = child_command("recorder", &data_dir);
                command.env(INSTANCE, instance);
                spawn_detached(command)
            });
            let remote = RemoteRecorder::new(state_dir(data), Some(launcher));
            let _ = app.control.set(Arc::new(RecordingControl::new(remote)));
        }
        app
    }

    fn handle(self: &Arc<Self>) -> HostHandle {
        self.clone()
    }

    fn remote(&self) -> &RemoteRecorder {
        self.control.get().unwrap().remote()
    }

    fn payloads(&self, name: &str) -> Vec<Value> {
        let events = self.events.lock().unwrap();
        let named = events.iter().filter(|(event, _)| event == name);
        named.map(|(_, payload)| payload.clone()).collect()
    }

    async fn wait_for(&self, name: &str) -> Value {
        wait_for(name, || self.payloads(name).into_iter().next()).await
    }
}

impl AppHost for App {
    fn emit_json(&self, event: &str, payload: &str) -> Result<(), String> {
        let payload = serde_json::from_str(payload).unwrap();
        self.events
            .lock()
            .unwrap()
            .push((event.to_string(), payload));
        Ok(())
    }
    fn database(&self) -> Option<DatabaseManager> {
        None
    }
    fn app_data_dir(&self) -> Result<PathBuf, String> {
        Ok(self.data.clone())
    }
    fn listen(&self, _: &str, _: Box<dyn Fn(&str) + Send + Sync>) -> ListenerId {
        0
    }
    fn unlisten(&self, _: ListenerId) {}
    fn read_setting(&self, _: &str, _: &str) -> Result<Option<Value>, String> {
        Ok(None)
    }
    fn write_setting(&self, _: &str, _: &str, _: Value) -> Result<(), String> {
        Ok(())
    }
    fn recording_control(&self) -> Option<Arc<RecordingControl>> {
        self.control.get().cloned()
    }
    fn encodes_recordings(&self) -> bool {
        false
    }
}

async fn wait_for<T>(what: &str, mut ready: impl FnMut() -> Option<T>) -> T {
    let begun = Instant::now();
    loop {
        if let Some(value) = ready() {
            return value;
        }
        assert!(
            begun.elapsed() < Duration::from_secs(20),
            "no {what} in time"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Two steady tones in real time through the production capture and writer.
#[derive(Default)]
struct Synthetic {
    running: Mutex<Option<Running>>,
}

struct Running {
    folder: PathBuf,
    state: Arc<RecordingState>,
    writer: WriterHandle,
    stop: Arc<AtomicBool>,
    feeder: std::thread::JoinHandle<()>,
}

impl Synthetic {
    fn begin(&self, host: &HostHandle, title: Option<String>) -> Result<(), String> {
        let title = title.unwrap_or_else(|| "Møde".into());
        if title == "afvist" {
            return Err("Microphone access required".into());
        }
        let folder = recordings(&host.app_data_dir()?).join(title);
        std::fs::create_dir_all(folder.join(RAW_DIR)).map_err(|e| e.to_string())?;
        let (sender, writer) = spawn_writer(folder.join(RAW_DIR), RATE, Arc::new(LogObserver))
            .map_err(|e| e.to_string())?;
        let state = RecordingState::new();
        state.set_audio_sender(sender);
        let device = Arc::new(AudioDevice::new("syntetisk".into(), DeviceKind::Input));
        let captures = [DeviceType::Microphone, DeviceType::System]
            .map(|kind| AudioCapture::new(device.clone(), state.clone(), RATE, 1, kind, None));
        state.start_recording().map_err(|e| e.to_string())?;
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = stop.clone();
        let feeder = std::thread::spawn(move || {
            let begun = Instant::now();
            let mut block = 0u64;
            while !stopping.load(Ordering::SeqCst) {
                let due = begun + Duration::from_millis((block + 1) * 10);
                std::thread::sleep(due.saturating_duration_since(Instant::now()));
                for (capture, hz) in captures.iter().zip([523.0, 880.0]) {
                    capture.process_audio_data(&sine(RATE, hz, 0.25, block * BLOCK as u64, BLOCK));
                }
                block += 1;
            }
            for capture in &captures {
                capture.flush_tail();
            }
        });
        *self.running.lock().unwrap() = Some(Running {
            folder,
            state,
            writer,
            stop,
            feeder,
        });
        host.emit("recording-started", json!({}))
    }

    fn end(&self, host: &HostHandle) -> Result<(), String> {
        let Some(running) = self.running.lock().unwrap().take() else {
            return Ok(());
        };
        running.stop.store(true, Ordering::SeqCst);
        running.feeder.join().unwrap();
        running.state.stop_recording();
        let summary = running.writer.join()?;
        assert_eq!(summary.lost_samples(), 0);
        host.emit(
            "recording-stopped",
            json!({
                "folder_path": running.folder,
                "meeting_name": "Møde",
                "audio_status": "ok",
            }),
        )
    }
}

struct SyntheticEngine {
    recording: Arc<Synthetic>,
    /// The first stop fails.
    stop_fails: AtomicBool,
}

impl SyntheticEngine {
    fn new() -> Arc<SyntheticEngine> {
        Arc::new(SyntheticEngine {
            recording: Arc::default(),
            stop_fails: AtomicBool::new(false),
        })
    }
}

impl Engine for SyntheticEngine {
    fn start(&self, host: HostHandle, title: Option<String>) -> CoreFuture<()> {
        let this = self.recording.clone();
        Box::pin(async move { this.begin(&host, title) })
    }
    fn pause(&self, host: HostHandle) -> CoreFuture<()> {
        if let Some(running) = &*self.recording.running.lock().unwrap() {
            running.state.pause_recording().unwrap();
        }
        Box::pin(async move { host.emit("recording-paused", json!({})) })
    }
    fn resume(&self, host: HostHandle) -> CoreFuture<()> {
        if let Some(running) = &*self.recording.running.lock().unwrap() {
            running.state.resume_recording().unwrap();
        }
        Box::pin(async move { host.emit("recording-resumed", json!({})) })
    }
    fn stop(&self, host: HostHandle) -> CoreFuture<()> {
        if self.stop_fails.swap(false, Ordering::SeqCst) {
            return Box::pin(async { Err("the device does not answer".into()) });
        }
        let this = self.recording.clone();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || this.end(&host))
                .await
                .unwrap()
        })
    }
    fn snapshot(&self) -> RecordingSnapshot {
        let running = self.recording.running.lock().unwrap();
        let Some(running) = &*running else {
            return RecordingSnapshot::default();
        };
        let (microphone_level, system_level) = running.state.take_peaks();
        RecordingSnapshot {
            is_recording: true,
            is_paused: running.state.is_paused(),
            active_seconds: running.state.get_active_recording_duration().unwrap_or(0.0),
            microphone: Some("syntetisk".into()),
            microphone_level,
            system_level,
            ..RecordingSnapshot::default()
        }
    }
}

fn recordings(data: &Path) -> PathBuf {
    data.join("optagelser")
}

fn child_command(role: &str, data: &Path) -> Command {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", "child_process", "--nocapture"])
        .env(ROLE, role)
        .env(DATA, data)
        .stdin(Stdio::null())
        .stdout(Stdio::null());
    command
}

/// Not a test of its own: the body of the processes the tests start.
#[test]
fn child_process() {
    let Ok(role) = std::env::var(ROLE) else {
        return;
    };
    let data = PathBuf::from(std::env::var_os(DATA).unwrap());
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        if role == "recorder" {
            let options = Options {
                // A test that fails must not leave a recorder running.
                orphan_after: Duration::from_secs(10),
                ..Options::new(state_dir(&data), std::env::var(INSTANCE).unwrap())
            };
            let host = App::new(&data, false);
            let server = Server::bind(options, host, SyntheticEngine::new()).await;
            server.unwrap().run(|| false).await;
        } else {
            let app = App::new(&data, true);
            control::start(app.handle(), Some("Møde".into()))
                .await
                .unwrap();
            // Until the test kills it.
            tokio::time::sleep(Duration::from_secs(60)).await;
        }
    });
}

struct KillOnDrop(Child);
impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Seconds of a track, and its longest stretch without sound.
fn measure(raw: &Path) -> Vec<(f64, f64)> {
    let scanned = scan_raw_tracks(raw, false).unwrap();
    assert!(scanned.problems.is_empty(), "{:?}", scanned.problems);
    let tracks = scanned.tracks.iter().map(|track| {
        let mut sources = vec![Source::Silence(track.offset_samples)];
        sources.extend(track.sources.iter().cloned());
        let mut reader = SourceReader::new(sources);
        let (mut block, mut total, mut quiet, mut longest) = (Vec::new(), 0usize, 0usize, 0usize);
        while reader.read_block(&mut block, BLOCK).unwrap() {
            total += block.len();
            let loud = block.iter().any(|s| s.unsigned_abs() > 200);
            quiet = if loud { 0 } else { quiet + block.len() };
            longest = longest.max(quiet);
        }
        let seconds = |samples: usize| samples as f64 / f64::from(RATE);
        (seconds(total), seconds(longest))
    });
    tracks.collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn killing_the_app_loses_no_audio_and_the_next_app_reattaches() {
    let dir = tempfile::tempdir().unwrap();
    let mut old_app = KillOnDrop(child_command("app", dir.path()).spawn().unwrap());
    let raw = recordings(dir.path()).join("Møde").join(RAW_DIR);
    wait_for("recording", || raw.is_dir().then_some(())).await;
    let recording_since = Instant::now();
    tokio::time::sleep(Duration::from_millis(1500)).await;

    // What an update does to the app, without the good manners.
    old_app.0.kill().unwrap();
    old_app.0.wait().unwrap();
    tokio::time::sleep(Duration::from_millis(1500)).await;

    let app = App::new(dir.path(), true);
    app.remote().attach(&app.handle()).await;
    assert_eq!(app.payloads(ATTACHED_EVENT).len(), 1);
    let snapshot = control::snapshot(&app.handle());
    assert!(snapshot.is_recording && !snapshot.is_paused);
    // The clock ran on while no app was there.
    assert!(snapshot.active_seconds > 2.5, "{snapshot:?}");
    wait_for("levels", || {
        let s = control::snapshot(&app.handle());
        (s.microphone_level > 0.1 && s.system_level > 0.1).then_some(())
    })
    .await;
    // A second start does not disturb it.
    let error = control::start(app.handle(), None).await.unwrap_err();
    assert!(error.contains("already in progress"), "{error}");

    let wall = recording_since.elapsed().as_secs_f64();
    control::stop(app.handle()).await.unwrap();
    let stopped = app.wait_for("recording-stopped").await;
    assert_eq!(stopped["audio_status"], "ok");
    assert!(!control::snapshot(&app.handle()).is_recording);
    let tracks = measure(&raw);
    assert_eq!(tracks.len(), 2);
    for (seconds, quiet) in tracks {
        assert!(seconds > wall - 0.5, "{seconds} s of {wall} s");
        assert!(quiet < 1.0, "a gap of {quiet} s");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pause_and_resume_reach_the_recorder_and_the_next_recording_gets_a_new_one() {
    let dir = tempfile::tempdir().unwrap();
    let app = App::new(dir.path(), true);
    let handle = app.handle();
    control::start(handle.clone(), Some("et".into()))
        .await
        .unwrap();
    let first = Active::load(&state_dir(dir.path())).unwrap();
    assert_ne!(first.pid, std::process::id());
    control::pause(handle.clone()).await.unwrap();
    app.wait_for("recording-paused").await;
    wait_for("pause", || {
        control::snapshot(&handle).is_paused.then_some(())
    })
    .await;
    control::resume(handle.clone()).await.unwrap();
    wait_for("resume", || {
        (!control::snapshot(&handle).is_paused).then_some(())
    })
    .await;
    control::stop(handle.clone()).await.unwrap();

    // At once, while the first recorder still lingers.
    control::start(handle.clone(), Some("to".into()))
        .await
        .unwrap();
    let second = Active::load(&state_dir(dir.path())).unwrap();
    assert_ne!(first.instance, second.instance);
    assert_ne!(first.pid, second.pid);
    control::stop(handle.clone()).await.unwrap();
    wait_for("both ends", || {
        (app.payloads("recording-stopped").len() == 2).then_some(())
    })
    .await;

    // A refusal keeps core's words, which pick the message under the button.
    let error = control::start(handle, Some("afvist".into()))
        .await
        .unwrap_err();
    assert_eq!(error, "Microphone access required");
}

/// An app at the level of frames, which reads only when told to.
struct RawApp(Stream);

impl RawApp {
    async fn connect(state: &Path) -> RawApp {
        let active = Active::load(state).unwrap();
        let mut app = RawApp(endpoint::connect(&active.endpoint).await.unwrap());
        app.send(json!({"type": "hello", "protocol": 1, "version": "0.5.5"}))
            .await
            .unwrap();
        app
    }

    async fn send(&mut self, message: Value) -> std::io::Result<()> {
        let bytes = message.to_string().into_bytes();
        self.0.write_u32(bytes.len() as u32).await?;
        self.0.write_all(&bytes).await?;
        self.0.flush().await
    }

    async fn request(&mut self, id: u64, command: Value) -> std::io::Result<()> {
        self.send(json!({"type": "request", "id": id, "command": command}))
            .await
    }

    async fn read(&mut self) -> std::io::Result<Value> {
        let len = self.0.read_u32().await?;
        let mut bytes = vec![0; len as usize];
        self.0.read_exact(&mut bytes).await?;
        Ok(serde_json::from_slice(&bytes).unwrap())
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_app_that_falls_behind_is_disconnected_and_can_come_back() {
    let dir = tempfile::tempdir().unwrap();
    let state = state_dir(dir.path());
    let server = Server::bind(
        Options::new(state.clone(), "bagud".into()),
        App::new(dir.path(), false),
        SyntheticEngine::new(),
    )
    .await
    .unwrap();
    let server = tokio::spawn(server.run(|| false));

    let mut slow = RawApp::connect(&state).await;
    slow.request(1, json!({"name": "start", "title": "Møde"}))
        .await
        .unwrap();
    // Every request is answered, but this app does not read: the channel
    // and the queue fill up.
    for id in 2..4000 {
        if slow.request(id, json!({"name": "unknown"})).await.is_err() {
            break;
        }
    }
    // It wakes up, reads what was sent, and finds the connection closed.
    let mut read = 0;
    tokio::time::timeout(Duration::from_secs(10), async {
        while slow.read().await.is_ok() {
            read += 1;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("still connected after {read} messages"));

    // The recording went on, and the app finds it again.
    let app = App::new(dir.path(), true);
    app.remote().attach(&app.handle()).await;
    assert!(control::snapshot(&app.handle()).is_recording);
    control::stop(app.handle()).await.unwrap();
    app.wait_for("recording-stopped").await;
    drop((app, slow));
    tokio::time::timeout(Duration::from_secs(10), server)
        .await
        .expect("the recorder exits")
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stop_that_fails_without_an_app_is_tried_again() {
    let dir = tempfile::tempdir().unwrap();
    let state = state_dir(dir.path());
    let options = Options {
        orphan_after: Duration::from_millis(500),
        ..Options::new(state.clone(), "igen".into())
    };
    let engine = SyntheticEngine::new();
    engine.stop_fails.store(true, Ordering::SeqCst);
    let server = Server::bind(options, App::new(dir.path(), false), engine.clone())
        .await
        .unwrap();
    let server = tokio::spawn(server.run(|| false));
    let mut app = RawApp::connect(&state).await;
    app.request(1, json!({"name": "start", "title": "Møde"}))
        .await
        .unwrap();
    while app.read().await.unwrap()["type"] != "response" {}
    drop(app);
    tokio::time::timeout(Duration::from_secs(10), server)
        .await
        .expect("the recorder exits")
        .unwrap();
    assert!(!engine.stop_fails.load(Ordering::SeqCst));
    assert!(Active::load(&state).is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_recording_that_ended_without_an_app_is_handed_over_until_it_is_saved() {
    let dir = tempfile::tempdir().unwrap();
    let state = state_dir(dir.path());
    let options = Options {
        orphan_after: Duration::from_millis(700),
        ..Options::new(state.clone(), "alene".into())
    };
    let server = Server::bind(options, App::new(dir.path(), false), SyntheticEngine::new())
        .await
        .unwrap();
    let server = tokio::spawn(server.run(|| false));
    {
        // An app starts the recording and goes away with its runtime.
        let state = state.clone();
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Runtime::new().unwrap();
            runtime.block_on(async {
                let mut app = RawApp::connect(&state).await;
                app.request(1, json!({"name": "start", "title": "Møde"}))
                    .await
                    .unwrap();
                tokio::time::sleep(Duration::from_millis(500)).await;
            });
        })
        .join()
        .unwrap();
    }
    // Nobody comes back: it stops, saves and exits by itself.
    tokio::time::timeout(Duration::from_secs(20), server)
        .await
        .expect("the recorder exits")
        .unwrap();
    assert!(Active::load(&state).is_none());

    // Each start of the app offers it again until the meeting is saved.
    let mut folder = String::new();
    for _ in 0..2 {
        let app = App::new(dir.path(), true);
        app.remote().attach(&app.handle()).await;
        app.remote().attach(&app.handle()).await;
        let stopped = app.payloads("recording-stopped");
        assert_eq!(stopped.len(), 1);
        folder = stopped[0]["folder_path"].as_str().unwrap().to_string();
        assert!(app.payloads(ATTACHED_EVENT).is_empty());
    }
    let app = App::new(dir.path(), true);
    app.remote().meeting_saved(folder).await;
    app.remote().attach(&app.handle()).await;
    assert!(app.payloads("recording-stopped").is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_dead_recorder_leaves_a_recording_that_can_be_recovered() {
    let dir = tempfile::tempdir().unwrap();
    let app = App::new(dir.path(), false);
    let recorder: Arc<Mutex<Option<KillOnDrop>>> = Arc::default();
    let (data, slot) = (dir.path().to_path_buf(), recorder.clone());
    let launcher: Launcher = Arc::new(move |instance| {
        let mut command = child_command("recorder", &data);
        *slot.lock().unwrap() = Some(KillOnDrop(command.env(INSTANCE, instance).spawn()?));
        Ok(Arc::default())
    });
    let remote = RemoteRecorder::new(state_dir(dir.path()), Some(launcher));
    let _ = app.control.set(Arc::new(RecordingControl::new(remote)));
    control::start(app.handle(), Some("Møde".into()))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(2500)).await;
    let root = recordings(dir.path());
    // Not offered while it is being recorded.
    assert!(tingskriver_core::recover::scan(&root).unwrap().is_empty());

    drop(recorder.lock().unwrap().take());
    let stopped = app.wait_for("recording-stopped").await;
    assert_eq!(stopped["reason"], LOST_REASON);
    assert!(!control::snapshot(&app.handle()).is_recording);
    let found = tingskriver_core::recover::scan(&root).unwrap();
    assert_eq!(found.len(), 1);
    assert!(found[0].duration_seconds > 1.0, "{found:?}");
}

#[cfg(unix)]
#[tokio::test]
async fn only_this_user_can_reach_the_recorder() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let state = state_dir(dir.path());
    let server = Server::bind(
        Options::new(state.clone(), "privat".into()),
        App::new(dir.path(), false),
        SyntheticEngine::new(),
    )
    .await
    .unwrap();
    let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&state), 0o700);
    let endpoint = Active::load(&state).unwrap().endpoint;
    assert_eq!(mode(Path::new(&endpoint)), 0o600);

    // One recorder at a time.
    let second = Server::bind(
        Options {
            lock_wait: Duration::from_millis(100),
            ..Options::new(state, "nummer-to".into())
        },
        App::new(dir.path(), false),
        SyntheticEngine::new(),
    )
    .await;
    assert!(second.is_err());
    drop(server);
}
