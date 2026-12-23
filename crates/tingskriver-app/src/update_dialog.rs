//! What the user sees of the updater (issue #170): the update dialog
//! (Tauri `UpdateDialog.tsx`), its notifications (`UpdateNotification.tsx`)
//! and the shared state behind the About dialog, Indstillinger and the
//! sidebar. The dialog draws the phase in `AppModel`; `update` runs it.

use gpui::{
    div, prelude::*, relative, AnyElement, App, Context, Entity, FocusHandle, FontWeight, Role,
    ScrollHandle, SharedString, Subscription, Window,
};
use gpui_component::{
    dialog::DialogFooter, h_flex, notification::Notification, v_flex, Icon, WindowExt,
};
use gpui_kit_assets::IconName;
use tingskriver_core::format_da;
use tingskriver_core::strings::{self, updates as text};
use tingskriver_core::updates::flow::{Action, Phase, Release};
use tingskriver_core::updates::notes::{self, Block};
use tingskriver_core::updates::settings::UpdateSettings;

use crate::controls::{self, Variant};
use crate::theme::{self, about_dialog as size, icon_size, space, typography};
use crate::ui::{palette, AppModel};
use crate::update::{self, Notice};

/// The update state every view reads (part of `AppModel`).
#[derive(Debug, Default)]
pub(crate) struct UpdateModel {
    pub(crate) phase: Phase,
    pub(crate) settings: UpdateSettings,
    /// The settings file could not be read; no automatic checks run.
    pub(crate) unreadable: bool,
    pub(crate) save_failed: bool,
}

impl UpdateModel {
    pub(crate) fn load(data_dir: Option<&std::path::Path>) -> Self {
        let read = match data_dir {
            Some(dir) => UpdateSettings::load(dir),
            None => Err("no application data folder".to_string()),
        };
        if let Err(error) = &read {
            log::warn!("The update settings could not be read: {error}");
        }
        UpdateModel {
            unreadable: read.is_err(),
            settings: read.unwrap_or_else(|_| UpdateSettings::unreadable()),
            phase: Phase::Idle,
            save_failed: false,
        }
    }

    /// A version waits for the user: the dot in the sidebar.
    pub(crate) fn waiting(&self) -> bool {
        self.phase.release().is_some()
    }
}

/// The update dialog. It lives as long as the window, so the dialog can be
/// closed while the download goes on.
pub(crate) struct UpdateView {
    model: Entity<AppModel>,
    /// The button Enter presses: the way forward in each phase. Every dialog
    /// gets its own handle: one that closes is drawn until its animation ends,
    /// and would take the focus from a new dialog with the same handle.
    primary: FocusHandle,
    notes_scroll: ScrollHandle,
    open: bool,
    /// "Søg efter opdateringer" was pressed: a version it finds opens the
    /// dialog.
    asked: bool,
    /// The phase drawn last, to move the focus when the buttons change.
    drawn: std::mem::Discriminant<Phase>,
    _observer: Subscription,
}

impl UpdateView {
    pub(crate) fn new(
        model: Entity<AppModel>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let observer = cx.observe_in(&model, window, |this, model, window, cx| {
            this.follow(&model, window, cx)
        });
        let drawn = std::mem::discriminant(&model.read(cx).update.phase);
        UpdateView {
            model,
            primary: cx.focus_handle(),
            notes_scroll: ScrollHandle::new(),
            open: false,
            asked: false,
            drawn,
            _observer: observer,
        }
    }

    fn follow(&mut self, model: &Entity<AppModel>, window: &mut Window, cx: &mut Context<Self>) {
        let phase = &model.read(cx).update.phase;
        let found = phase.release().is_some();
        let checking = *phase == Phase::Checking;
        let drawn = std::mem::discriminant(phase);
        // Only a new phase answers the click; the model also changes for other
        // reasons before the check has reached it.
        if self.asked && !checking && self.drawn != drawn {
            self.asked = false;
            if found {
                self.show(window, cx);
            }
        }
        if self.drawn != drawn {
            self.drawn = drawn;
            if self.open {
                // The focused button may be gone in the new phase.
                self.primary.focus(window, cx);
            }
            cx.notify();
        } else if self.open {
            cx.notify();
        }
    }

    /// "Søg efter opdateringer" (`About.tsx` `handleCheckForUpdates`): a
    /// version that already waits is shown at once.
    pub(crate) fn check(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.model.read(cx).update.phase {
            Phase::Unavailable => {
                window.push_notification(Notification::info(text::UNAVAILABLE), cx)
            }
            ref phase if phase.release().is_some() => self.show(window, cx),
            _ => {
                self.asked = true;
                update::request_check();
            }
        }
    }

    /// Open the dialog over whatever is on the screen.
    pub(crate) fn show(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.open {
            return;
        }
        self.open = true;
        let primary = cx.focus_handle();
        self.primary = primary.clone();
        let view = cx.entity();
        window.defer(cx, move |window, cx| {
            show_dialog(view, primary.clone(), window, cx);
            primary.focus(window, cx);
        });
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open = false;
        window.close_dialog(cx);
    }

    /// Close the dialog of work that has finished by itself. This dialog may
    /// lie on top of it (opened from the tray), and the window can only close
    /// the topmost dialog or all of them: close all, and show this one again.
    pub(crate) fn close_finished_work(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let shown = std::mem::take(&mut self.open);
        window.close_all_dialogs(cx);
        if shown {
            self.show(window, cx);
        }
    }

    /// The buttons of the dialog whose way forward has the handle `primary`.
    fn footer(&self, primary: &FocusHandle, cx: &mut Context<Self>) -> AnyElement {
        let phase = &self.model.read(cx).update.phase;
        let close = |label: &'static str| {
            controls::button("update-close", Variant::Outline)
                .label(label)
                .on_click(cx.listener(|this, _, window, cx| this.close(window, cx)))
        };
        let forward = |id: &'static str, label: &'static str, act: fn()| {
            controls::button(id, Variant::Primary)
                .track_focus(primary)
                .label(label)
                .on_click(move |_, _, _| act())
        };
        let footer = DialogFooter::new();
        let footer = match phase {
            Phase::Available(_) => footer.child(close(text::LATER)).child(
                forward("update-install", text::INSTALL, update::request_download)
                    .icon(Icon::from(IconName::Download).size(icon_size::SM)),
            ),
            Phase::Ready(_) => footer.child(close(text::RESTART_LATER)).child(forward(
                "update-restart",
                text::RESTART_NOW,
                update::request_restart,
            )),
            Phase::Failed { action, .. } => {
                let retry = match action {
                    Action::Check => update::request_check,
                    Action::Download => update::request_download,
                    Action::Restart => update::request_restart,
                };
                footer
                    .child(close(text::CLOSE))
                    .child(forward("update-retry", text::RETRY, retry))
            }
            // Waiting goes on when the dialog closes; the other button stops
            // waiting.
            Phase::Blocked { action, .. } => {
                let label = match action {
                    Action::Restart => text::RESTART_LATER,
                    _ => text::CANCEL_WAIT,
                };
                footer
                    .child(
                        controls::button("update-postpone", Variant::Outline)
                            .label(label)
                            .on_click(cx.listener(|this, _, window, cx| {
                                update::postpone();
                                this.close(window, cx);
                            })),
                    )
                    .child(close(text::CLOSE).track_focus(primary))
            }
            // The app is about to close by itself.
            Phase::Restarting(_) => footer,
            _ => footer.child(close(text::CLOSE).track_focus(primary)),
        };
        div()
            .key_context(controls::DIALOG_BUTTONS)
            .child(footer)
            .into_any_element()
    }

    /// The current and the new version, and the download size.
    fn facts(&self, release: &Release, cx: &App) -> AnyElement {
        let palette = palette(cx);
        let row = |label: &'static str, value: String, accent: bool| {
            h_flex()
                .id(label)
                .role(Role::Label)
                .aria_value(text::fact(label, &value))
                .justify_between()
                .child(div().text_color(palette.muted_foreground).child(label))
                .child(
                    div()
                        .font_weight(FontWeight::MEDIUM)
                        .when(accent, |this| this.text_color(palette.primary))
                        .child(value),
                )
        };
        let current = self.model.read(cx).display_version.to_string();
        v_flex()
            .gap(space::SM)
            .child(row(text::CURRENT, current, false))
            .child(row(text::NEW, release.version.clone(), true))
            .when_some(release.size, |this, bytes| {
                this.child(row(text::SIZE, format_da::file_size(bytes), false))
            })
            .into_any_element()
    }

    /// The release notes in a box that scrolls with the mouse and the arrow
    /// keys, or a link to the release when the package has none.
    fn changes(&self, release: &Release, cx: &mut Context<Self>) -> AnyElement {
        let palette = palette(cx);
        let blocks = notes::blocks(&release.notes);
        if blocks.is_empty() {
            let url = update::release_url(&release.version);
            return v_flex()
                .gap(space::XS)
                .child(
                    div()
                        .id("update-notes-missing")
                        .role(Role::Label)
                        .aria_value(text::NOTES_MISSING)
                        .text_color(palette.muted_foreground)
                        .child(text::NOTES_MISSING),
                )
                .child(
                    controls::small_button("update-notes-online", Variant::Outline)
                        .label(text::NOTES_ONLINE)
                        .on_click(move |_, _, cx| cx.open_url(&url)),
                )
                .into_any_element();
        }
        // Each line has a role and a name: plain text is invisible to a
        // screen reader.
        let lines = blocks.into_iter().enumerate().map(|(index, block)| {
            let line = |role: Role, note: &str| {
                h_flex()
                    .id(("update-note", index))
                    .role(role)
                    .aria_label(note.to_string())
                    .items_start()
                    .gap(space::SM)
            };
            match block {
                Block::Heading(note) => line(Role::Heading, &note)
                    .font_weight(FontWeight::MEDIUM)
                    .child(note),
                Block::Text(note) => {
                    line(Role::Paragraph, &note).child(div().flex_1().min_w_0().child(note))
                }
                Block::Bullet(note) => line(Role::ListItem, &note)
                    .child(div().flex_none().child(text::NOTES_BULLET))
                    .child(div().flex_1().min_w_0().child(note)),
            }
        });
        v_flex()
            .gap(space::XS)
            .child(div().font_weight(FontWeight::MEDIUM).child(text::NOTES))
            .child(
                v_flex()
                    .id("update-notes")
                    .role(Role::Document)
                    .aria_label(text::NOTES)
                    .tab_index(0)
                    .max_h(size::NOTES_MAX_HEIGHT)
                    .overflow_y_scroll()
                    .track_scroll(&self.notes_scroll)
                    .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, _, cx| {
                        if controls::scroll_by_key(&this.notes_scroll, event) {
                            cx.stop_propagation();
                            cx.notify();
                        }
                    }))
                    .p(space::MD)
                    .gap(space::XS)
                    .rounded(theme::RADIUS_LG)
                    .border_1()
                    .border_color(palette.border)
                    .focus_visible(|style| style.border_color(palette.ring))
                    .bg(palette.background)
                    .children(lines),
            )
            .into_any_element()
    }

    fn progress(&self, percent: u8, cx: &App) -> AnyElement {
        let palette = palette(cx);
        v_flex()
            .gap(space::XS)
            .child(
                div()
                    .id("update-progress")
                    .role(Role::ProgressIndicator)
                    .aria_label(text::DOWNLOADING_TITLE)
                    .aria_min_numeric_value(0.)
                    .aria_max_numeric_value(100.)
                    .aria_numeric_value(percent.into())
                    .w_full()
                    .h(size::PROGRESS_HEIGHT)
                    .rounded(theme::RADIUS_FULL)
                    .bg(palette.muted)
                    .overflow_hidden()
                    .child(
                        div()
                            .h_full()
                            .w(relative(f32::from(percent) / 100.))
                            .rounded(theme::RADIUS_FULL)
                            .bg(palette.primary),
                    ),
            )
            .child(
                div()
                    .text_size(typography::XS)
                    .text_color(palette.muted_foreground)
                    .child(text::downloaded_percent(percent)),
            )
            .into_any_element()
    }
}

impl Render for UpdateView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = palette(cx);
        let phase = self.model.read(cx).update.phase.clone();
        let detail = match &phase {
            Phase::Failed { action, .. } => text::failed(*action).to_string(),
            phase => text::status(phase),
        };
        let help = |line: &'static str| {
            div()
                .id(line)
                .role(Role::Label)
                .aria_value(line)
                .text_color(palette.muted_foreground)
                .child(line)
                .into_any_element()
        };
        let mut body = v_flex()
            .key_context(controls::DIALOG_BUTTONS)
            .font_family(typography::SANS)
            .text_size(typography::SM)
            .line_height(relative(typography::LINE_HEIGHT))
            .text_color(palette.foreground)
            .gap(space::LG)
            .pb(space::LG)
            .child(
                div()
                    .id("update-status")
                    .role(Role::Status)
                    .aria_label(SharedString::from(detail.clone()))
                    .text_color(palette.muted_foreground)
                    .child(detail),
            );
        match &phase {
            Phase::Available(release) | Phase::Blocked { release, .. } => {
                body = body
                    .child(self.facts(release, cx))
                    .child(self.changes(release, cx));
            }
            Phase::Ready(release) => {
                body = body
                    .child(self.facts(release, cx))
                    .child(self.changes(release, cx))
                    .child(help(text::READY_HELP));
            }
            Phase::Downloading { percent, .. } => {
                body = body
                    .child(self.progress(*percent, cx))
                    .child(help(text::DOWNLOADING_HELP));
            }
            Phase::Failed { problem, .. } => {
                let problem = text::problem_text(*problem);
                body = body
                    .child(
                        div()
                            .id("update-error")
                            .role(Role::Alert)
                            .aria_label(problem)
                            .p(space::MD)
                            .rounded(theme::RADIUS_LG)
                            .border_1()
                            .border_color(palette.destructive.opacity(size::ERROR_BORDER))
                            .bg(theme::over(
                                palette.destructive,
                                palette.background,
                                size::ERROR_TINT,
                            ))
                            .text_color(palette.destructive)
                            .child(problem),
                    )
                    .child(help(text::FAILED_UNCHANGED));
            }
            _ => {}
        }
        body
    }
}

/// The dialog's icon and title for a phase.
fn title(phase: &Phase, cx: &App) -> impl IntoElement {
    let palette = palette(cx);
    let (icon, color, title) = match phase {
        Phase::Available(_) => (IconName::Download, palette.primary, text::AVAILABLE_TITLE),
        Phase::Blocked { .. } => (IconName::Clock, palette.primary, text::BLOCKED_TITLE),
        Phase::Downloading { .. } => (
            IconName::LoaderCircle,
            palette.primary,
            text::DOWNLOADING_TITLE,
        ),
        Phase::Ready(_) => (IconName::CircleCheckBig, palette.primary, text::READY_TITLE),
        Phase::Restarting(_) => (
            IconName::LoaderCircle,
            palette.primary,
            text::RESTARTING_TITLE,
        ),
        Phase::Failed { .. } => (
            IconName::CircleAlert,
            palette.destructive,
            text::FAILED_TITLE,
        ),
        _ => (IconName::Download, palette.primary, text::SETTINGS_TITLE),
    };
    h_flex()
        .gap(space::SM)
        .child(Icon::from(icon).size(icon_size::MD).text_color(color))
        .child(crate::ui::section_title(title))
}

fn show_dialog(
    view: Entity<UpdateView>,
    primary: FocusHandle,
    window: &mut Window,
    cx: &mut App,
) {
    window.open_dialog(cx, move |dialog, _, cx| {
        let title = {
            let phase = &view.read(cx).model.read(cx).update.phase;
            title(phase, cx).into_any_element()
        };
        let footer = view.update(cx, |view, cx| view.footer(&primary, cx));
        let closed = view.clone();
        dialog
            .w(size::UPDATE_WIDTH)
            .p(space::XL)
            .centered()
            .title(title)
            .child(view.clone())
            .footer(footer)
            .on_close(move |_, _, cx| closed.update(cx, |view, _| view.open = false))
    });
}

/// Follow the updater: the phase goes to the views and the tray, and its
/// notices to the window.
pub(crate) fn follow(
    listener: update::Listener,
    tray: impl Fn(tingskriver_host::TrayUpdate) + 'static,
    model: Entity<AppModel>,
    cx: &mut App,
) {
    let update::Listener {
        mut phase,
        mut notices,
    } = listener;
    cx.spawn(async move |cx| loop {
        let now = phase.borrow_and_update().clone();
        tray(tingskriver_host::TrayUpdate {
            text: text::tray(&now),
            waiting: now.release().is_some(),
        });
        model.update(cx, |model, cx| {
            model.update.phase = now;
            cx.notify();
        });
        if phase.changed().await.is_err() {
            break;
        }
    })
    .detach();
    cx.spawn(async move |cx| {
        while let Some(notice) = notices.recv().await {
            cx.update(|cx| match notice {
                Notice::Quit => cx.quit(),
                notice => crate::ui::show_update_notice(notice, cx),
            });
        }
    })
    .detach();
}

/// The notification for `notice` with "Se detaljer", or `None` while the
/// dialog already shows the same.
pub(crate) fn notification(
    notice: &Notice,
    view: &Entity<UpdateView>,
    cx: &App,
) -> Option<Notification> {
    if view.read(cx).open {
        return None;
    }
    let (title, line) = match notice {
        Notice::Available(version) => (text::AVAILABLE_TITLE, text::available_line(version)),
        Notice::Ready(version) => (text::READY_TITLE, text::ready_line(version)),
        Notice::AskRestart(version) => (text::READY_TITLE, text::ask_restart(version)),
        Notice::Quit => return None,
    };
    let details = view.downgrade();
    Some(
        Notification::info(line)
            .title(title)
            .icon(Icon::from(IconName::Download))
            // The user asked for the restart: the question stays until it is
            // answered.
            .autohide(!matches!(notice, Notice::AskRestart(_)))
            .action(move |_, _, _| {
                let details = details.clone();
                controls::small_button("update-details", Variant::Link)
                    .label(strings::UPDATE_DETAILS)
                    .on_click(move |_, window, cx| {
                        let _ = details.update(cx, |view, cx| view.show(window, cx));
                    })
            }),
    )
}

/// Synthetic updater states of the screenshot tests.
#[cfg(feature = "screenshot-tests")]
pub(crate) fn fixture(variant: crate::ui::FixtureVariant) -> UpdateModel {
    use crate::ui::{FixtureUpdate, FixtureVariant};
    use tingskriver_core::updates::flow::{Activity, Problem};
    let FixtureVariant::Update(state) = variant else {
        return UpdateModel::default();
    };
    let release = Release {
        version: "0.0.1-test".into(),
        size: Some(48_600_000),
        notes: FIXTURE_NOTES.into(),
    };
    UpdateModel {
        phase: match state {
            FixtureUpdate::None => Phase::UpToDate,
            FixtureUpdate::Checking => Phase::Checking,
            FixtureUpdate::Available | FixtureUpdate::Settings => Phase::Available(release),
            FixtureUpdate::Downloading => Phase::Downloading {
                release,
                percent: 42,
            },
            FixtureUpdate::Ready => Phase::Ready(release),
            FixtureUpdate::Blocked => Phase::Blocked {
                release,
                action: Action::Restart,
                by: Activity::Recording,
            },
            FixtureUpdate::Failed => Phase::Failed {
                problem: Problem::Untrusted,
                action: Action::Download,
                release: Some(release),
            },
        },
        ..UpdateModel::default()
    }
}

#[cfg(feature = "screenshot-tests")]
const FIXTURE_NOTES: &str = "# Tingskriver 0.0.1-test

## Nyt

- Opdateringer kan ses og styres i appen ([#170](https://example.invalid/170)).
- **Hurtigere** søgning i mødelisten.

## Rettet

- Mikrofonen skifter ikke længere, når et headset tages af midt i et møde.
- Eksport til `.docx` beholder æ, ø og å i filnavnet.
- Vinduet husker sin plads på skærm nummer to.
";
