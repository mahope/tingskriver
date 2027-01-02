//! Real GPUI scene rasterization. No desktop capture or production services.
use crate::{fixtures, pixel_compare};

use anyhow::{bail, Context, Result};
use gpui::{prelude::*, px, size, KeyDownEvent, KeyUpEvent, Keystroke, PlatformInput};
use gpui_component::{Root, ThemeMode, WindowExt};
use std::{path::PathBuf, sync::Arc};
use tingskriver_app::{
    assets, recording,
    startup::DbState,
    theme,
    ui::{self, FixtureVariant, Page, Shell},
};
use tingskriver_core::strings::settings_tabs as strings;
use tingskriver_host::recorder::{Phase, RecorderState};

type ContextType = gpui::HeadlessAppContext;

fn context() -> ContextType {
    gpui::HeadlessAppContext::with_platform(
        gpui_platform::current_platform(true).text_system(),
        Arc::new(assets::Assets),
        gpui_platform::current_headless_renderer,
    )
}

/// Tab to "Byggeoplysninger og diagnose" in the About dialog and press
/// Enter. A dialog closes on Enter unless its content says otherwise.
fn about_sections_open_with_enter(runtime: &tokio::runtime::Runtime) -> Result<()> {
    let mut cx = context();
    cx.update(|cx| {
        gpui_component::init(cx);
        assets::register_fonts(cx);
        theme::apply(ThemeMode::Light, cx);
    });
    let mut shell = None;
    let build = |window: &mut gpui::Window, cx: &mut gpui::App| {
        let view = Shell::fixture(
            Page::About,
            DbState::NotCreated,
            FixtureVariant::Plain,
            runtime.handle().clone(),
            window,
            cx,
        );
        shell = Some(view.clone());
        cx.new(|cx| Root::new(view, window, cx))
    };
    let window = cx.open_window(size(px(1100.0), px(760.0)), build)?;
    cx.run_until_parked();
    for key in ["", "tab", "tab", "tab", "enter"] {
        if !key.is_empty() {
            let keystroke = Keystroke::parse(key)?;
            cx.update_window(window.into(), |_, window, cx| {
                let down = KeyDownEvent {
                    keystroke: keystroke.clone(),
                    is_held: false,
                    prefer_character_input: false,
                };
                window.dispatch_event(PlatformInput::KeyDown(down), cx);
                window.dispatch_event(PlatformInput::KeyUp(KeyUpEvent { keystroke }), cx);
            })?;
        }
        cx.run_until_parked();
        cx.update(|cx| crate::native::draw_frame(window.into(), cx))?;
    }
    let open = cx.update_window(window.into(), |_, window, cx| window.has_active_dialog(cx))?;
    if !open {
        bail!("Enter on a section of the About dialog closed the dialog");
    }
    let shell = shell.context("The window was built without a shell")?;
    if !cx.update(|cx| shell.read(cx).about_build_open(cx)) {
        bail!("Enter did not unfold the build details of the About dialog");
    }
    cx.update_window(window.into(), |_, window, _| window.remove_window())?;
    Ok(())
}

/// Recorder, tray and importer reach the main window from outside it. That
/// used to borrow the window's root, which the notification then read: GPUI
/// panicked and the app ended, also when a recording started (#311).
fn the_main_window_can_be_reached_from_outside(runtime: &tokio::runtime::Runtime) -> Result<()> {
    let mut cx = context();
    cx.update(|cx| {
        gpui_component::init(cx);
        assets::register_fonts(cx);
        theme::apply(ThemeMode::Light, cx);
    });
    let mut shell = None;
    let build = |window: &mut gpui::Window, cx: &mut gpui::App| {
        let view = Shell::fixture(
            Page::Home,
            DbState::NotCreated,
            FixtureVariant::Plain,
            runtime.handle().clone(),
            window,
            cx,
        );
        shell = Some(view.clone());
        cx.new(|cx| Root::new(view, window, cx))
    };
    let window = cx.open_window(size(px(1100.0), px(760.0)), build)?;
    cx.run_until_parked();
    let shell = shell.context("The window was built without a shell")?;
    cx.update(|cx| ui::fixture_main_window(&shell, window.into(), cx));
    cx.update(ui::fixture_reach_main_window);
    cx.run_until_parked();
    cx.update(|cx| crate::native::draw_frame(window.into(), cx))?;
    let shown = cx.update_window(window.into(), |_, window, cx| {
        window.notifications(cx).len()
    })?;
    if shown != 3 {
        bail!("The main window shows {shown} of 3 notifications");
    }
    cx.update_window(window.into(), |_, window, _| window.remove_window())?;
    Ok(())
}

/// Nothing may be lost while the app runs in the tray: messages wait for the
/// window, and the system shows what cannot wait (#337). A message sent from
/// a click in the window is shown too (#338).
fn messages_reach_a_closed_window(runtime: &tokio::runtime::Runtime) -> Result<()> {
    let mut cx = gpui::TestAppContext::build_with_text_system(
        gpui::TestDispatcher::new(0),
        None,
        gpui_platform::current_platform(true).text_system(),
    );
    cx.update(|cx| {
        cx.set_quit_mode(gpui::QuitMode::Explicit);
        // Without an identity the platform shows no system notifications.
        cx.set_app_identity("dk.mahoje.tingskriver", "Tingskriver");
        gpui_component::init(cx);
        assets::register_fonts(cx);
        theme::apply(ThemeMode::Light, cx);
    });
    let (states, receiver) = tokio::sync::watch::channel(RecorderState::default());
    let window = cx.update(|cx| {
        cx.open_window(Default::default(), |window, cx| {
            let view = Shell::fixture(
                Page::Home,
                DbState::NotCreated,
                FixtureVariant::Plain,
                runtime.handle().clone(),
                window,
                cx,
            );
            let root = cx.new(|cx| Root::new(view.clone(), window, cx));
            ui::fixture_main_window(&view, window.window_handle(), cx);
            root
        })
    })?;
    cx.update(|cx| recording::fixture_announce_start_and_stop(receiver, cx));
    cx.run_until_parked();

    // As in a click: the window is in use while the message is sent.
    cx.update_window(window.into(), |_, _, cx| ui::fixture_notify(cx))?;
    cx.run_until_parked();
    let shown = cx.update_window(window.into(), |_, window, cx| {
        window.notifications(cx).len()
    })?;
    if shown != 1 {
        bail!("The window shows {shown} of 1 message sent from a click");
    }

    cx.update_window(window.into(), |_, window, _| window.remove_window())?;
    cx.run_until_parked();
    for (phase, text) in [
        (Phase::Recording, strings::NOTIFY_STARTED),
        (Phase::Stopping, strings::NOTIFY_STOPPED),
    ] {
        states.send_modify(|state| state.phase = phase);
        cx.run_until_parked();
        let shown = cx.shown_system_notifications();
        let last = shown.last().map(|shown| shown.body.as_ref());
        if last != Some(text) {
            bail!("With the window closed, {phase:?} did not give {text:?} but {last:?}");
        }
    }
    let details = "Opdigtet fejl i Opdigtet møde";
    cx.update(|cx| recording::fixture_recorder_error(details, cx));
    cx.run_until_parked();
    let shown = cx.shown_system_notifications();
    if shown.last().map(|shown| shown.body.as_ref()) != Some(strings::NOTIFY_PROBLEM) {
        bail!("With the window closed, an error from the recorder was not shown");
    }
    if format!("{shown:?}").contains("Opdigtet") {
        bail!("The details of the error left the window");
    }

    // The error waits for the window; the start and the stop are over.
    cx.update(ui::show_main_window);
    cx.run_until_parked();
    let window = *cx.windows().last().context("The window did not open")?;
    let shown = cx.update_window(window, |_, window, cx| window.notifications(cx).len())?;
    if shown != 1 {
        bail!("The reopened window shows {shown} of 1 waiting message");
    }
    cx.update_window(window, |_, window, _| window.remove_window())?;
    cx.run_until_parked();
    cx.quit();
    Ok(())
}

pub fn run() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let update = args == ["--update"];
    let capture = args == ["--capture"];
    if !args.is_empty() && !update && !capture {
        bail!("Usage: screenshots [--update|--capture]");
    }
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let golden = root.join("tests/golden").join(std::env::consts::OS);
    let output = std::env::var_os("TINGSKRIVER_SCREENSHOT_OUTPUT")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            root.join("../../target/screenshots")
                .join(std::env::consts::OS)
        });
    std::fs::create_dir_all(&output)?;
    if update {
        std::fs::create_dir_all(&golden)?;
    }
    let runtime = tokio::runtime::Runtime::new()?;
    about_sections_open_with_enter(&runtime)?;
    the_main_window_can_be_reached_from_outside(&runtime)?;
    messages_reach_a_closed_window(&runtime)?;
    let mut failures = Vec::new();
    let mut light_images = std::collections::HashMap::new();
    // Page::ALL is also the navigation source, so new pages cannot silently
    // escape the golden inventory.
    for (appearance, mode) in [("light", ThemeMode::Light), ("dark", ThemeMode::Dark)] {
        for (scenario, page, db, variant) in fixtures() {
            let mut cx = context();
            cx.update(|cx| {
                gpui_component::init(cx);
                // AnimationElement uses wall-clock time, not the test scheduler.
                cx.set_reduce_motion(true);
                assets::register_fonts(cx);
                theme::apply(mode, cx);
            });
            let build = |window: &mut gpui::Window, cx: &mut gpui::App| {
                let shell = Shell::fixture(page, db, variant, runtime.handle().clone(), window, cx);
                cx.new(|cx| Root::new(shell, window, cx))
            };
            let window = cx.open_window(size(px(1100.0), px(760.0)), build)?;
            cx.run_until_parked();
            // Root initializes its window theme on construction; pin the
            // fixture appearance afterwards, independently of the desktop.
            cx.update(|cx| theme::apply(mode, cx));
            // Draw twice: first layout resolves lazy component state/assets.
            for _ in 0..2 {
                cx.update(|cx| crate::native::draw_frame(window.into(), cx))?;
                cx.run_until_parked();
            }
            let crate::native::CapturedFrame {
                image: actual,
                expected,
                minimum,
            } = cx.update(|cx| crate::native::capture_frame(window.into(), cx))?;
            let name = format!("{scenario}-{appearance}.png");
            actual.save(output.join(&name))?;
            if scenario == "loading" {
                std::thread::sleep(std::time::Duration::from_millis(100));
                cx.update(|cx| crate::native::draw_frame(window.into(), cx))?;
                cx.run_until_parked();
                let later = cx.update(|cx| crate::native::capture_frame(window.into(), cx))?;
                if actual != later.image {
                    bail!("{name}: loading animation changed between frames");
                }
            }
            if !pixel_compare::valid_viewport(actual.dimensions(), expected, minimum) {
                bail!(
                    "{name}: expected full viewport {expected:?}, got {:?}",
                    actual.dimensions()
                );
            }
            if appearance == "light" {
                light_images.insert(scenario.clone(), actual.clone());
            } else {
                let light = &light_images[&scenario];
                if light.dimensions() != actual.dimensions()
                    || pixel_compare::changed_pixels(light.as_raw(), actual.as_raw(), 2)
                        < actual.width() as usize * actual.height() as usize / 2
                {
                    bail!("{scenario}: light and dark must render visibly different themes");
                }
            }
            if update {
                actual.save(golden.join(&name))?;
            } else if !capture {
                let result = (|| -> Result<()> {
                    let expected = image::open(golden.join(&name))
                        .with_context(|| format!("Missing golden {name}; update explicitly"))?
                        .to_rgba8();
                    if expected.dimensions() != actual.dimensions() {
                        expected.save(output.join(format!("expected-{name}")))?;
                        bail!(
                            "Image dimensions differ: {:?} versus {:?}",
                            expected.dimensions(),
                            actual.dimensions()
                        );
                    }
                    let changed =
                        pixel_compare::changed_pixels(expected.as_raw(), actual.as_raw(), 2);
                    // Up to 0.01% of pixels may differ beyond two channel levels.
                    if changed > actual.width() as usize * actual.height() as usize / 10_000 {
                        expected.save(output.join(format!("expected-{name}")))?;
                        let diff =
                            image::RgbaImage::from_fn(actual.width(), actual.height(), |x, y| {
                                if expected
                                    .get_pixel(x, y)
                                    .0
                                    .iter()
                                    .zip(actual.get_pixel(x, y).0.iter())
                                    .any(|(a, b)| a.abs_diff(*b) > 2)
                                {
                                    image::Rgba([255, 0, 100, 255])
                                } else {
                                    image::Rgba([0, 0, 0, 255])
                                }
                            });
                        diff.save(output.join(format!("diff-{name}")))?;
                        bail!("{changed} changed pixels");
                    }
                    Ok(())
                })();
                if let Err(error) = result {
                    failures.push(format!("{name}: {error:#}"));
                }
            }
            println!("Rendered {name}");
            cx.update_window(window.into(), |_, window, _| window.remove_window())?;
        }
    }
    std::fs::write(
        output.join("result.txt"),
        if failures.is_empty() {
            if capture {
                "Capture smoke test passed (no golden comparison)".into()
            } else if update {
                "Reference images updated (no golden comparison)".into()
            } else {
                "All golden images matched".into()
            }
        } else {
            failures.join("\n")
        },
    )?;
    if !failures.is_empty() {
        bail!("{}", failures.join("\n"));
    }
    Ok(())
}
