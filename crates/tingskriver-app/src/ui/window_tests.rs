//! Regression tests for #311: messages to the main window while core reports
//! something. `WindowHandle<Root>::update` holds `Root` while the closure
//! runs, and gpui-component's window functions read `Root` again, so GPUI
//! panicked. On Windows that happens inside a window procedure, which cannot
//! unwind: the whole app aborted. These tests run the real window with GPUI's
//! test platform, without drawing on a screen or opening a sound device.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gpui::{AnyWindowHandle, TestAppContext};
use serde_json::json;
use tingskriver_core::audio::recording_commands::RecordingSnapshot;
use tingskriver_core::host::{HostExt as _, HostHandle};
use tingskriver_host::recorder::{CoreFuture, Notice, Phase, RecorderCore};
use tingskriver_host::{Bridge, Recorder};

use super::*;

/// The app's main window on a fixture model, opened the way the app does it.
fn open(cx: &mut TestAppContext, runtime: &Handle, recorder: Option<Arc<Recorder>>) {
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::assets::register_fonts(cx);
        let model = cx.new(|_| {
            let mut model = AppModel::fixture(Page::Home, DbState::NotCreated, runtime.clone());
            model.recorder = recorder;
            model
        });
        crate::onboarding::set_fixture(None, model.clone(), cx);
        init(model, cx);
        show_main_window(cx);
    });
    cx.run_until_parked();
    assert_eq!(cx.windows().len(), 1, "the main window is open");
}

fn window(cx: &TestAppContext) -> AnyWindowHandle {
    cx.windows()[0]
}

fn notifications(cx: &mut TestAppContext) -> usize {
    let window = window(cx);
    cx.update(|cx| {
        window
            .update(cx, |_, window, cx| window.notifications(cx).len())
            .unwrap()
    })
}

fn has_dialog(cx: &mut TestAppContext) -> bool {
    let window = window(cx);
    cx.update(|cx| {
        window
            .update(cx, |_, window, cx| window.has_active_dialog(cx))
            .unwrap()
    })
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap()
}

#[gpui::test]
fn a_recorder_notice_reaches_the_window(cx: &mut TestAppContext) {
    let runtime = runtime();
    open(cx, runtime.handle(), None);
    cx.update(|cx| crate::recording::show_notice(Notice::Success("Gemt".into()), cx));
    assert_eq!(notifications(cx), 1);
}

#[gpui::test]
fn an_update_notice_reaches_the_window(cx: &mut TestAppContext) {
    let runtime = runtime();
    open(cx, runtime.handle(), None);
    cx.update(|cx| show_update_ready("0.0.1-test".into(), cx));
    assert_eq!(notifications(cx), 1);
}

#[gpui::test]
fn an_mcp_action_reaches_the_window(cx: &mut TestAppContext) {
    let runtime = runtime();
    open(cx, runtime.handle(), None);
    cx.update(|cx| show_mcp_action("start_recording".into(), cx));
    assert_eq!(notifications(cx), 1);
}

#[gpui::test]
fn about_opens_from_the_tray_and_core_can_close_a_dialog(cx: &mut TestAppContext) {
    let runtime = runtime();
    open(cx, runtime.handle(), None);
    cx.update(show_about);
    assert!(has_dialog(cx));
    cx.update(close_main_dialog);
    assert!(!has_dialog(cx));
}

/// Core without sound devices: the commands emit the events the real ones do.
#[derive(Default)]
struct FakeCore(Arc<Mutex<RecordingSnapshot>>);

const FOLDER: &str = "/optagelser/test";
const AUDIO_FILE: &str = "/optagelser/test/audio.mp4";

impl RecorderCore for FakeCore {
    fn start(&self, app: HostHandle, _title: String) -> CoreFuture<()> {
        let snapshot = self.0.clone();
        Box::pin(async move {
            app.emit("recording-starting", json!({}))?;
            snapshot.lock().unwrap().is_recording = true;
            app.emit("recording-started", json!({}))
        })
    }

    fn pause(&self, _app: HostHandle) -> CoreFuture<()> {
        Box::pin(async { Ok(()) })
    }

    fn resume(&self, _app: HostHandle) -> CoreFuture<()> {
        Box::pin(async { Ok(()) })
    }

    fn stop(&self, app: HostHandle) -> CoreFuture<()> {
        let snapshot = self.0.clone();
        Box::pin(async move {
            app.emit("recording-shutdown-progress", json!({"stage": "saving"}))?;
            *snapshot.lock().unwrap() = RecordingSnapshot::default();
            app.emit(
                "recording-stopped",
                json!({"folder_path": FOLDER, "meeting_name": "Test", "audio_status": "ok"}),
            )?;
            app.emit(
                "recording-audio-finalized",
                json!({"meeting_folder": FOLDER, "status": "ok", "message": "",
                       "audio_file": AUDIO_FILE}),
            )
        })
    }

    fn snapshot(&self) -> RecordingSnapshot {
        self.0.lock().unwrap().clone()
    }

    fn save_meeting(&self, _: HostHandle, _: String, _: String) -> CoreFuture<String> {
        Box::pin(async { Ok("meeting-1".to_string()) })
    }

    fn transcribe(&self, _: HostHandle, _: String, _: String) -> CoreFuture<()> {
        Box::pin(async { Ok(()) })
    }
}

/// Run the app until `done`; the recorder works on tokio's own threads.
fn wait_for(
    cx: &mut TestAppContext,
    what: &str,
    round: usize,
    mut done: impl FnMut(&mut TestAppContext) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        cx.run_until_parked();
        if done(cx) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {what}, round {round}"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn shell_is_recording(cx: &mut TestAppContext) -> bool {
    cx.update(|cx| {
        let shell = cx.global::<Globals>().shell.as_ref().unwrap().upgrade();
        shell.unwrap().read(cx).home.is_recording()
    })
}

/// 20 recordings in a row. `show_window` shows the window first, as the
/// `Request::NewRecording` branch in `lib.rs` does for the tray and the
/// shortcut. That branch itself is not run here; try it on Windows.
fn record_20_times(cx: &mut TestAppContext, show_window: bool) {
    cx.executor().allow_parking();
    let runtime = runtime();
    let data_dir = std::env::temp_dir()
        .join("tingskriver-app-311")
        .join(std::process::id().to_string())
        .join(show_window.to_string());
    let bridge = Arc::new(Bridge::new(data_dir));
    let (recorder, _task) = Recorder::start(
        bridge.clone(),
        runtime.handle().clone(),
        Arc::new(FakeCore::default()),
        bridge.subscribe(),
    );
    let mut notices = recorder.take_notices().unwrap();
    cx.spawn(|cx| async move {
        while let Some(notice) = notices.recv().await {
            cx.update(|cx| crate::recording::show_notice(notice, cx));
        }
    })
    .detach();
    open(cx, runtime.handle(), Some(recorder.clone()));

    for round in 1..=20 {
        if show_window {
            cx.update(show_main_window);
        }
        recorder.start_recording();
        wait_for(cx, "the start reminder", round, |cx| {
            shell_is_recording(cx) && notifications(cx) > 0
        });
        clear_notifications(cx);

        recorder.stop_recording();
        wait_for(cx, "the saved notice", round, |cx| {
            recorder.state().phase == Phase::Idle
                && !shell_is_recording(cx)
                && notifications(cx) > 0
        });
        clear_notifications(cx);
    }
}

fn clear_notifications(cx: &mut TestAppContext) {
    let window = window(cx);
    cx.update(|cx| {
        window
            .update(cx, |_, window, cx| window.clear_notifications(cx))
            .unwrap()
    });
}

#[gpui::test]
fn recording_20_times_from_the_window_never_reenters_root(cx: &mut TestAppContext) {
    record_20_times(cx, false);
}

#[gpui::test]
fn recording_20_times_with_the_window_shown_first_never_reenters_root(cx: &mut TestAppContext) {
    record_20_times(cx, true);
}
