//! Real GPUI scene rasterization. No desktop capture or production services.
use crate::{fixtures, pixel_compare};

use anyhow::{bail, Context, Result};
use gpui::{prelude::*, px, size};
use gpui_component::{Root, ThemeMode};
use std::{path::PathBuf, sync::Arc};
use tingskriver_app::{assets, theme, ui::Shell};

type ContextType = gpui::HeadlessAppContext;

fn context() -> ContextType {
    gpui::HeadlessAppContext::with_platform(
        gpui_platform::current_platform(true).text_system(),
        Arc::new(assets::Assets),
        gpui_platform::current_headless_renderer,
    )
}

/// The scenarios to render. `TINGSKRIVER_SCREENSHOT_ONLY=update,about` keeps
/// names that start with one of the words, and `TINGSKRIVER_SCREENSHOT_SHARD=2/4`
/// the second of four parts, so parts can run at the same time (each with its
/// own `TINGSKRIVER_SCREENSHOT_OUTPUT`). Without them every scenario runs.
fn selected(names: &[String], only: Option<&str>, shard: Option<&str>) -> Result<Vec<String>> {
    let (part, parts) = match shard {
        None => (1, 1),
        Some(shard) => shard
            .split_once('/')
            .and_then(|(part, parts)| Some((part.parse().ok()?, parts.parse().ok()?)))
            .filter(|(part, parts): &(usize, usize)| (1..=*parts).contains(part))
            .with_context(|| format!("TINGSKRIVER_SCREENSHOT_SHARD={shard}: write 1/4 to 4/4"))?,
    };
    let chosen: Vec<String> = names
        .iter()
        .filter(|name| only.is_none_or(|only| only.split(',').any(|word| name.starts_with(word))))
        .enumerate()
        .filter(|(index, _)| index % parts == part - 1)
        .map(|(_, name)| name.clone())
        .collect();
    if chosen.is_empty() {
        bail!("No screenshot scenario matches; nothing would be checked");
    }
    Ok(chosen)
}

/// The update dialog without a mouse (issue #170): the way forward has the
/// focus, Shift+Tab reaches the other button, and Enter and Escape work.
fn update_dialog_keyboard(runtime: &tokio::runtime::Handle) -> Result<()> {
    use gpui_component::WindowExt;
    use tingskriver_app::ui::{FixtureUpdate, FixtureVariant, Page};
    for (state, keys, closed) in [
        (FixtureUpdate::Available, &["escape"][..], true),
        // "Hent og installér" keeps the dialog open.
        (FixtureUpdate::Available, &["enter"], false),
        // "Senere", "Genstart senere" and "Luk".
        (FixtureUpdate::Available, &["shift-tab", "enter"], true),
        (FixtureUpdate::Ready, &["shift-tab", "enter"], true),
        (FixtureUpdate::Blocked, &["enter"], true),
        (FixtureUpdate::Failed, &["shift-tab", "enter"], true),
        (FixtureUpdate::Downloading, &["enter"], true),
        // "Søg efter opdateringer" in About.
        (FixtureUpdate::None, &["enter"], false),
    ] {
        let mut cx = context();
        cx.update(|cx| {
            gpui_component::init(cx);
            cx.set_reduce_motion(true);
            assets::register_fonts(cx);
            theme::apply(ThemeMode::Light, cx);
        });
        let window = cx.open_window(size(px(1100.0), px(760.0)), |window, cx| {
            let shell = Shell::fixture(
                Page::Home,
                tingskriver_app::startup::DbState::NotCreated,
                FixtureVariant::Update(state),
                runtime.clone(),
                window,
                cx,
            );
            cx.new(|cx| Root::new(shell, window, cx))
        })?;
        let settle = |cx: &mut ContextType| -> Result<bool> {
            for _ in 0..2 {
                cx.run_until_parked();
                cx.update(|cx| crate::native::draw_frame(window.into(), cx))?;
            }
            cx.update_window(window.into(), |_, window, cx| window.has_active_dialog(cx))
        };
        if !settle(&mut cx)? {
            bail!("{state:?}: the update dialog did not open");
        }
        for key in keys {
            let keystroke = gpui::Keystroke::parse(key)?;
            // Down and up: a button is pressed when the key is let go.
            cx.update_window(window.into(), |_, window, cx| {
                let down = gpui::KeyDownEvent {
                    keystroke: keystroke.clone(),
                    is_held: false,
                    prefer_character_input: false,
                };
                window.dispatch_event(gpui::PlatformInput::KeyDown(down), cx);
                let up = gpui::KeyUpEvent { keystroke };
                window.dispatch_event(gpui::PlatformInput::KeyUp(up), cx);
            })?;
            settle(&mut cx)?;
        }
        if settle(&mut cx)? == closed {
            bail!("{state:?}: after {keys:?} the dialog should be closed: {closed}");
        }
        cx.update_window(window.into(), |_, window, _| window.remove_window())?;
    }
    println!("The update dialog works from the keyboard");
    Ok(())
}

/// Work in a dialog finishes by itself (an import, a recovery) while the update
/// dialog lies on top: only the dialog of the work closes. A closed update
/// dialog stays closed, and it can be opened again.
fn finished_work_under_the_update_dialog(runtime: &tokio::runtime::Handle) -> Result<()> {
    use gpui_component::WindowExt;
    use std::{cell::Cell, rc::Rc};
    use tingskriver_app::ui::{self, FixtureUpdate, FixtureVariant, Page};
    for dismissed in [false, true] {
        let mut cx = context();
        cx.update(|cx| {
            gpui_component::init(cx);
            cx.set_reduce_motion(true);
            assets::register_fonts(cx);
            theme::apply(ThemeMode::Light, cx);
        });
        let work_drawn = Rc::new(Cell::new(false));
        let drawn = work_drawn.clone();
        let window = cx.open_window(size(px(1100.0), px(760.0)), |window, cx| {
            // Deferred before the fixture defers the update dialog, which
            // therefore ends up on top.
            window.defer(cx, move |window, cx| {
                window.open_dialog(cx, move |dialog, _, _| {
                    drawn.set(true);
                    dialog.child("work")
                })
            });
            let shell = Shell::fixture(
                Page::Home,
                tingskriver_app::startup::DbState::NotCreated,
                FixtureVariant::Update(FixtureUpdate::Blocked),
                runtime.clone(),
                window,
                cx,
            );
            cx.new(|cx| Root::new(shell, window, cx))
        })?;
        // Is a dialog open, and is one of them the work?
        let settle = |cx: &mut ContextType| -> Result<(bool, bool)> {
            for _ in 0..2 {
                cx.run_until_parked();
                work_drawn.set(false);
                cx.update(|cx| crate::native::draw_frame(window.into(), cx))?;
            }
            let open =
                cx.update_window(window.into(), |_, window, cx| window.has_active_dialog(cx))?;
            Ok((open, work_drawn.get()))
        };
        let expect = |step: &str, is: (bool, bool), should: (bool, bool)| {
            if is != should {
                bail!("{step} (dismissed: {dismissed}): (open, work) is {is:?}, not {should:?}");
            }
            Ok(())
        };
        expect("both open", settle(&mut cx)?, (true, true))?;
        let press_escape = |cx: &mut ContextType| {
            cx.update_window(window.into(), |_, window, cx| {
                let down = gpui::KeyDownEvent {
                    keystroke: gpui::Keystroke::parse("escape")?,
                    is_held: false,
                    prefer_character_input: false,
                };
                window.dispatch_event(gpui::PlatformInput::KeyDown(down), cx);
                anyhow::Ok(())
            })?
        };
        if dismissed {
            press_escape(&mut cx)?;
            expect("update dialog closed", settle(&mut cx)?, (true, true))?;
        }
        cx.update_window(window.into(), |_, window, cx| {
            ui::close_finished_dialog(window, cx)
        })?;
        expect("work finished", settle(&mut cx)?, (!dismissed, false))?;
        if !dismissed {
            press_escape(&mut cx)?;
            expect("update dialog closed", settle(&mut cx)?, (false, false))?;
        }
        cx.update_window(window.into(), |_, window, _| window.remove_window())?;
    }
    println!("Finished work leaves the update dialog open");
    Ok(())
}

/// Regression (issue #170): with animations on, the update dialog that closes
/// is drawn together with the one that replaces it. They shared a focus
/// handle, so the new dialog lost the focus and no key reached it.
fn update_dialog_keyboard_after_finished_work(runtime: &tokio::runtime::Handle) -> Result<()> {
    use gpui_component::{dialog::ANIMATION_DURATION, WindowExt};
    use tingskriver_app::ui::{self, FixtureUpdate, FixtureVariant, Page};
    // The transitions follow the wall clock, so wait between the frames.
    const WHOLE_TRANSITION: u32 = 12;
    let pause = *ANIMATION_DURATION * 2 / WHOLE_TRANSITION;
    let mut failures = Vec::new();
    // A key while the old dialog is still leaving, and one after it is gone.
    for (key, frames) in [
        ("escape", 2),
        ("enter", 2),
        ("escape", WHOLE_TRANSITION),
        ("enter", WHOLE_TRANSITION),
    ] {
        let mut cx = context();
        cx.update(|cx| {
            gpui_component::init(cx);
            cx.set_reduce_motion(false);
            assets::register_fonts(cx);
            theme::apply(ThemeMode::Light, cx);
        });
        let window = cx.open_window(size(px(1100.0), px(760.0)), |window, cx| {
            window.defer(cx, |window, cx| {
                window.open_dialog(cx, |dialog, _, _| dialog.child("work"))
            });
            // "Luk" has the focus in this state, so Enter closes the dialog.
            let shell = Shell::fixture(
                Page::Home,
                tingskriver_app::startup::DbState::NotCreated,
                FixtureVariant::Update(FixtureUpdate::Blocked),
                runtime.clone(),
                window,
                cx,
            );
            cx.new(|cx| Root::new(shell, window, cx))
        })?;
        let draw = |cx: &mut ContextType, frames: u32| -> Result<bool> {
            for _ in 0..frames {
                cx.run_until_parked();
                cx.update(|cx| crate::native::draw_frame(window.into(), cx))?;
                std::thread::sleep(pause);
            }
            cx.run_until_parked();
            cx.update_window(window.into(), |_, window, cx| window.has_active_dialog(cx))
        };
        if !draw(&mut cx, WHOLE_TRANSITION)? {
            bail!("The update dialog did not open");
        }
        cx.update_window(window.into(), |_, window, cx| {
            ui::close_finished_dialog(window, cx)
        })?;
        if !draw(&mut cx, frames)? {
            bail!("The update dialog did not stay open");
        }
        let keystroke = gpui::Keystroke::parse(key)?;
        cx.update_window(window.into(), |_, window, cx| {
            let down = gpui::KeyDownEvent {
                keystroke: keystroke.clone(),
                is_held: false,
                prefer_character_input: false,
            };
            window.dispatch_event(gpui::PlatformInput::KeyDown(down), cx);
            let up = gpui::KeyUpEvent { keystroke };
            window.dispatch_event(gpui::PlatformInput::KeyUp(up), cx);
        })?;
        if draw(&mut cx, 2)? {
            failures.push(format!(
                "{key} after {frames} frames does not close the update dialog"
            ));
        }
        cx.update_window(window.into(), |_, window, _| window.remove_window())?;
    }
    if !failures.is_empty() {
        bail!("{}", failures.join("\n"));
    }
    println!("The update dialog works from the keyboard after finished work");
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
    let names: Vec<String> = fixtures().into_iter().map(|fixture| fixture.0).collect();
    let selected = selected(
        &names,
        std::env::var("TINGSKRIVER_SCREENSHOT_ONLY").ok().as_deref(),
        std::env::var("TINGSKRIVER_SCREENSHOT_SHARD")
            .ok()
            .as_deref(),
    )?;
    println!("{} of {} scenarios", selected.len(), names.len());
    let runtime = tokio::runtime::Runtime::new()?;
    let mut failures = Vec::new();
    if selected.iter().any(|name| name == "update-available") {
        update_dialog_keyboard(runtime.handle())?;
        finished_work_under_the_update_dialog(runtime.handle())?;
        update_dialog_keyboard_after_finished_work(runtime.handle())?;
    }
    let mut light_images = std::collections::HashMap::new();
    // Page::ALL is also the navigation source, so new pages cannot silently
    // escape the golden inventory.
    for (appearance, mode) in [("light", ThemeMode::Light), ("dark", ThemeMode::Dark)] {
        for (scenario, page, db, variant) in fixtures() {
            if !selected.contains(&scenario) {
                continue;
            }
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
