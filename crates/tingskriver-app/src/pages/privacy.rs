//! Privatliv, a sub-page of Indstillinger (#84): the "Kun lokal" and private
//! mode switches, what can leave the machine, and automatic deletion of audio.
//! Every decision is core's (`tingskriver_core::privacy`); this page reads,
//! saves and draws.

use std::{cell::Cell, future::Future, path::PathBuf, pin::Pin, sync::Arc, time::Duration};

use gpui::{div, prelude::*, AnyElement, App, Context, Entity, SharedString, Window};
use gpui_component::{dialog::DialogFooter, h_flex, v_flex, Disableable, WindowExt};
use gpui_kit_assets::IconName;
use tingskriver_core::database::manager::DatabaseManager;
use tingskriver_core::privacy::{
    cleanup, private_mode,
    report::{self, Row},
    retention::{AudioRetention, DictationRetention, MeetingRetention},
    settings::{self, PrivacySettings},
};
use tingskriver_core::providers::{secrets::CredentialManager, ProviderService};
use tingskriver_core::strings::privacy as text;

use super::settings::{alert, field_label, settings_section, switch_row, tab_column};
use crate::controls::{self, Segment, Variant};
use crate::startup::DbState;
use crate::theme::{layout, space, typography};
use crate::ui::{heading, muted, palette, AppModel, Level, Page, Shell};

/// How often the page checks whether private mode changed elsewhere (the
/// tray, or the automatic off time).
const WATCH: Duration = Duration::from_secs(1);

const HOURS: [(u32, &str); 4] = [
    (0, text::PRIVATE_HOURS_NEVER),
    (1, text::PRIVATE_HOURS_1),
    (4, text::PRIVATE_HOURS_4),
    (8, text::PRIVATE_HOURS_8),
];
const DICTATION: [(DictationRetention, &str); 2] = [
    (DictationRetention::Immediately, text::KEEP_IMMEDIATELY),
    (DictationRetention::Hours24, text::KEEP_24_HOURS),
];
const MEETING: [(MeetingRetention, &str); 4] = [
    (MeetingRetention::Immediately, text::KEEP_IMMEDIATELY),
    (MeetingRetention::Days7, text::KEEP_7_DAYS),
    (MeetingRetention::Days30, text::KEEP_30_DAYS),
    (MeetingRetention::Never, text::KEEP_FOREVER),
];

/// The saved configuration as last read.
#[derive(Debug, Clone)]
pub(crate) struct Loaded {
    /// `None`: `privacy.json` cannot be read, so its controls are locked.
    pub(crate) settings: Option<PrivacySettings>,
    pub(crate) local_only: bool,
    pub(crate) rows: Vec<Row>,
}

/// Part of `SettingsModel`.
#[derive(Debug, Default)]
pub(crate) struct PrivacyModel {
    pub(crate) loaded: Option<Loaded>,
    pub(crate) private_on: bool,
    busy: bool,
    error: Option<String>,
    /// Set once the page has asked for the configuration; a `Cell` because
    /// drawing only reads the model.
    requested: Cell<bool>,
    watching: Cell<bool>,
    /// Counts reads, so only the newest one is shown.
    reads: u64,
    pub(crate) scroll: gpui::ScrollHandle,
}

impl PrivacyModel {
    /// Show a choice as soon as it is made, so the next click starts from it
    /// and not from the copy read before the save. A read already on its way
    /// is dropped; the save reads again when it is done.
    fn apply(&mut self, edit: impl FnOnce(&mut PrivacySettings)) {
        self.reads += 1;
        if let Some(settings) = self.loaded.as_mut().and_then(|l| l.settings.as_mut()) {
            edit(settings);
        }
    }
}

#[cfg(feature = "screenshot-tests")]
impl PrivacyModel {
    /// Two synthetic configurations; the rows come from core's own report.
    pub(crate) fn fixture(cloud: bool) -> Self {
        use tingskriver_core::dictation::settings::DictationSettings;
        use tingskriver_core::summary::llm_client::LLMProvider;

        let mut sources = report::Sources {
            dictation: DictationSettings {
                enabled: true,
                engine: if cloud { "auto" } else { "local" }.into(),
                ..Default::default()
            },
            summary: Some((LLMProvider::BuiltInAI, None)),
            ..Default::default()
        };
        if cloud {
            sources.syv_key = true;
            // The same saved key, so Måling can use it too.
            sources.provider_keys = vec![tingskriver_core::providers::model::SYV_ID.into()];
            sources.summary = Some((LLMProvider::Claude, None));
            sources.delivery = vec![report::DeliveryTarget {
                name: "Arkiv".into(),
                folder: true,
            }];
            sources.calendar = true;
            sources.mcp = Some((
                tingskriver_core::mcp::Access::Marked,
                tingskriver_core::mcp::Settings {
                    enabled: true,
                    summary: true,
                    ..Default::default()
                },
            ));
            sources.update_check = true;
        }
        PrivacyModel {
            loaded: Some(Loaded {
                settings: Some(PrivacySettings {
                    meeting_audio: if cloud {
                        MeetingRetention::Days30
                    } else {
                        MeetingRetention::Never
                    },
                    ..Default::default()
                }),
                local_only: false,
                rows: report::rows(&sources),
            }),
            private_on: cloud,
            requested: Cell::new(true),
            ..Default::default()
        }
    }
}

/// Read the configuration again.
fn reload(model: &Entity<AppModel>, cx: &mut App) {
    let state = model.read(cx);
    let (Some(dir), DbState::Ready(db)) = (state.app_data_dir.clone(), &state.db) else {
        return;
    };
    let pool = db.pool().clone();
    let delivery = state.settings.delivery.opened();
    let runtime = state.runtime.clone();
    let read = model.update(cx, |m, _| {
        m.settings.privacy.requested.set(true);
        m.settings.privacy.reads += 1;
        m.settings.privacy.reads
    });
    let task = runtime.spawn(async move {
        let sources = report::gather(
            &dir,
            &pool,
            delivery.as_ref(),
            crate::update::updates_active(),
        )
        .await?;
        let settings = tokio::task::spawn_blocking(move || settings::load(&dir))
            .await
            .map_err(|_| text::SETTINGS_UNREADABLE.to_string())?;
        Ok::<_, String>((settings, sources.config.local_only, report::rows(&sources)))
    });
    let model = model.clone();
    cx.spawn(async move |cx| {
        let result = task
            .await
            .unwrap_or_else(|_| Err(text::FLOWS_FAILED.to_string()));
        model.update(cx, |m, cx| {
            let privacy = &mut m.settings.privacy;
            // While a change is being saved, the file is not to be trusted.
            if privacy.reads != read || privacy.busy {
                return;
            }
            match result {
                Ok((settings, local_only, rows)) => {
                    match &settings {
                        Err(error) => privacy.error = Some(error.clone()),
                        // A read that works again clears the failed one.
                        Ok(_) if privacy.error.as_deref() == Some(text::FLOWS_FAILED) => {
                            privacy.error = None
                        }
                        Ok(_) => {}
                    }
                    privacy.loaded = Some(Loaded {
                        settings: settings.ok(),
                        local_only,
                        rows,
                    });
                }
                // Never leave an old overview that may no longer be true.
                Err(error) => {
                    log::warn!("The privacy overview could not be read: {error}");
                    privacy.loaded = None;
                    privacy.error = Some(text::FLOWS_FAILED.to_string());
                }
            }
            cx.notify();
        });
    })
    .detach();
}

type Work = Pin<Box<dyn Future<Output = Result<(), String>> + Send>>;

/// Run a change on the runtime, then read the configuration again.
fn change(
    model: Entity<AppModel>,
    cx: &mut App,
    work: impl FnOnce(PathBuf, DatabaseManager) -> Work,
) {
    let state = model.read(cx);
    let (Some(dir), DbState::Ready(db)) = (state.app_data_dir.clone(), &state.db) else {
        return;
    };
    let task = work(dir, db.clone());
    let task = state.runtime.spawn(task);
    model.update(cx, |m, cx| {
        m.settings.privacy.busy = true;
        m.settings.privacy.error = None;
        cx.notify();
    });
    cx.spawn(async move |cx| {
        let result = task
            .await
            .unwrap_or_else(|_| Err(text::SETTINGS_SAVE_FAILED.to_string()));
        model.update(cx, |m, cx| {
            m.settings.privacy.busy = false;
            m.settings.privacy.error = result.err();
            cx.notify();
        });
        cx.update(|cx| reload(&model, cx));
    })
    .detach();
}

fn set_local_only(model: Entity<AppModel>, on: bool, cx: &mut App) {
    change(model, cx, move |dir, db| {
        Box::pin(async move {
            ProviderService::new(&dir, Arc::new(CredentialManager))
                .set_local_only(db.pool(), on)
                .await
                .map_err(|error| {
                    log::warn!("Kun lokal could not be saved: {error}");
                    text::LOCAL_ONLY_SAVE_FAILED.to_string()
                })
        })
    });
}

/// Save one choice. A changed deletion choice applies at once.
fn save(
    model: Entity<AppModel>,
    edit: impl FnOnce(&mut PrivacySettings) + Copy + Send + 'static,
    cx: &mut App,
) {
    model.update(cx, |m, _| m.settings.privacy.apply(edit));
    change(model, cx, move |dir, db| {
        Box::pin(async move {
            let target = dir.clone();
            let (before, after) =
                tokio::task::spawn_blocking(move || settings::update(&target, edit))
                    .await
                    .map_err(|_| text::SETTINGS_SAVE_FAILED.to_string())??;
            if after.dictation_audio != before.dictation_audio {
                if let Ok(dictation) = tingskriver_core::dictation::service::get() {
                    dictation.expire_audio().await;
                    dictation.notify_history_changed();
                }
            }
            if after.meeting_audio == before.meeting_audio {
                return Ok(());
            }
            match cleanup::run(&dir, db.pool(), tingskriver_host::old_app_is_running).await? {
                None => Err(text::CLEANUP_OLD_APP.to_string()),
                Some(report) if report.failed > 0 => Err(text::CLEANUP_FAILED.to_string()),
                Some(_) => Ok(()),
            }
        })
    });
}

fn set_private(model: &Entity<AppModel>, on: bool, cx: &mut App) {
    let mode = private_mode::global();
    if on {
        let state = model.read(cx);
        let shown = state.settings.privacy.loaded.as_ref();
        // The switch works before the page has read the file; the tray reads
        // it in the same way.
        let hours = shown
            .and_then(|l| l.settings)
            .or_else(|| settings::load(state.app_data_dir.as_ref()?).ok())
            .map_or(0, |s| s.private_hours);
        mode.enable(hours);
    } else {
        mode.disable();
    }
    model.update(cx, |m, cx| {
        m.settings.privacy.private_on = mode.is_active();
        cx.notify();
    });
    reload(model, cx);
}

/// Deleting sooner than before removes files at once, so it is confirmed.
fn deletes_sooner(from: AudioRetention, to: AudioRetention) -> bool {
    match (from.duration(), to.duration()) {
        (_, None) => false,
        (None, Some(_)) => true,
        (Some(from), Some(to)) => to < from,
    }
}

/// The warning before audio starts being deleted sooner.
pub(crate) fn confirm_deletion(
    message: &'static str,
    on_confirm: impl Fn(&mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    let on_confirm = std::rc::Rc::new(on_confirm);
    window.open_dialog(cx, move |dialog, _, cx| {
        let on_confirm = on_confirm.clone();
        dialog
            .w(crate::theme::sidebar::CONFIRM_DIALOG_WIDTH)
            .title(crate::ui::section_title(text::CONFIRM_TITLE))
            .child(
                v_flex()
                    .gap(space::SM)
                    .pb(space::XL)
                    .child(muted(message, cx)),
            )
            .footer(
                DialogFooter::new()
                    .gap(space::LG)
                    .child(
                        controls::button("retention-cancel", Variant::Ghost)
                            .label(text::CONFIRM_CANCEL)
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        controls::button("retention-confirm", Variant::Danger)
                            .label(text::CONFIRM_OK)
                            .on_click(move |_, window, cx| {
                                window.close_dialog(cx);
                                on_confirm(cx);
                            }),
                    ),
            )
    });
}

impl Shell {
    /// Show the page and read the configuration as it is now.
    pub(crate) fn open_privacy(&mut self, cx: &mut Context<Self>) {
        self.page = Page::Privacy;
        self.model.update(cx, |m, _| {
            m.settings.privacy.requested.set(false);
            m.settings.privacy.error = None;
        });
        cx.notify();
    }

    /// Follow private mode while the page is shown.
    fn watch_privacy(&self, cx: &mut Context<Self>) {
        let state = self.model.read(cx);
        // Screenshot fixtures have no data folder and keep their own state.
        if state.app_data_dir.is_none() || state.settings.privacy.watching.replace(true) {
            return;
        }
        let model = self.model.clone();
        cx.spawn(async move |shell, cx| {
            // The host opens the delivery queue in the background.
            let mut queue = model.read_with(cx, |m, _| m.settings.delivery.opened().is_some());
            loop {
                let shown = shell
                    .update(cx, |shell, _| shell.page == Page::Privacy)
                    .unwrap_or(false);
                if !shown {
                    model.update(cx, |m, _| m.settings.privacy.watching.set(false));
                    return;
                }
                let on = private_mode::global().is_active();
                let opened = model.read_with(cx, |m, _| m.settings.delivery.opened().is_some());
                let opened_now = opened && !queue;
                queue = opened;
                if model.update(cx, |m, cx| {
                    let changed = m.settings.privacy.private_on != on;
                    m.settings.privacy.private_on = on;
                    if changed {
                        cx.notify();
                    }
                    changed
                }) || opened_now
                {
                    cx.update(|cx| reload(&model, cx));
                }
                cx.background_executor().timer(WATCH).await;
            }
        })
        .detach();
    }

    pub(crate) fn privacy_page(&self, cx: &mut Context<Self>) -> AnyElement {
        self.watch_privacy(cx);
        let state = self.model.read(cx);
        if !state.settings.privacy.requested.get() && matches!(state.db, DbState::Ready(_)) {
            state.settings.privacy.requested.set(true);
            let model = self.model.clone();
            cx.defer(move |cx| reload(&model, cx));
        }
        let header = self.sub_page_header(
            "privacy-back",
            text::TITLE,
            |this, cx| {
                this.page = Page::Settings;
                cx.notify();
            },
            cx,
        );
        let body = tab_column(vec![
            self.privacy_flows(cx),
            self.privacy_switches(cx),
            self.privacy_retention(cx),
            self.privacy_link(cx),
        ]);
        v_flex()
            .id("page-privacy")
            .size_full()
            .child(header)
            .child(
                v_flex()
                    .id("privacy-scroll")
                    .track_scroll(&self.model.read(cx).settings.privacy.scroll)
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_y_scroll()
                    .child(
                        div()
                            .w_full()
                            .max_w(layout::SETTINGS_MAX)
                            .px(space::XXL)
                            .py(space::XL)
                            .child(body),
                    ),
            )
            .into_any_element()
    }

    fn privacy_switches(&self, cx: &mut Context<Self>) -> AnyElement {
        let privacy = &self.model.read(cx).settings.privacy;
        let loaded = privacy.loaded.as_ref();
        let busy = privacy.busy;
        let local_only = loaded.is_some_and(|l| l.local_only);
        let saved = loaded.and_then(|l| l.settings);
        let private_on = privacy.private_on;

        let model = self.model.clone();
        let local = switch_row(
            "privacy-local-only",
            text::LOCAL_ONLY_TITLE,
            Some(text::LOCAL_ONLY_HINT),
            controls::switch("privacy-local-only-switch")
                .checked(local_only)
                .disabled(busy || loaded.is_none())
                .accessibility_label(text::LOCAL_ONLY_TITLE)
                .on_click(move |value, _, cx| set_local_only(model.clone(), *value, cx)),
            cx,
        );
        let model = self.model.clone();
        let private = switch_row(
            "privacy-private",
            text::PRIVATE_TITLE,
            Some(text::PRIVATE_HINT),
            controls::switch("privacy-private-switch")
                .checked(private_on)
                .accessibility_label(text::PRIVATE_TITLE)
                .on_click(move |value, _, cx| set_private(&model, *value, cx)),
            cx,
        );
        let mut body = v_flex().gap(space::LG).child(local).child(private);
        if let Some(saved) = saved {
            let model = self.model.clone();
            body = body.child(choice(
                "privacy-hours",
                text::PRIVATE_HOURS,
                HOURS.map(|(_, label)| label).to_vec(),
                HOURS.iter().position(|(h, _)| *h == saved.private_hours),
                move |index, _, cx| {
                    let hours = HOURS[index].0;
                    if busy || hours == saved.private_hours {
                        return;
                    }
                    if private_mode::global().is_active() {
                        private_mode::global().enable(hours);
                    }
                    save(model.clone(), move |s| s.private_hours = hours, cx);
                },
                cx,
            ));
        }
        if let Some(error) = &self.model.read(cx).settings.privacy.error {
            body = body.child(alert("privacy-error", error, cx));
        }
        settings_section(
            "privacy-controls",
            None,
            None,
            body.into_any_element(),
            false,
            cx,
        )
    }

    fn privacy_flows(&self, cx: &mut Context<Self>) -> AnyElement {
        let privacy = &self.model.read(cx).settings.privacy;
        let palette = palette(cx);
        let body = match &privacy.loaded {
            None if privacy.error.is_some() => {
                let model = self.model.clone();
                h_flex()
                    .child(
                        controls::button("privacy-refresh", Variant::Outline)
                            .label(text::FLOWS_REFRESH)
                            .on_click(move |_, _, cx| reload(&model, cx)),
                    )
                    .into_any_element()
            }
            None => muted(text::FLOWS_LOADING, cx).into_any_element(),
            Some(loaded) => {
                let mut list = v_flex().gap(space::MD);
                if !loaded.rows.iter().any(|row| row.leaves) {
                    list = list.child(muted(text::FLOWS_NOTHING_LEAVES, cx));
                }
                for (index, (leaves, title)) in [(true, text::LEAVES), (false, text::STAYS)]
                    .into_iter()
                    .enumerate()
                {
                    let group: Vec<&Row> = loaded
                        .rows
                        .iter()
                        .filter(|row| row.leaves == leaves)
                        .collect();
                    if group.is_empty() {
                        continue;
                    }
                    list = list.child(
                        v_flex()
                            .id(("privacy-flows", index))
                            .role(gpui::Role::List)
                            .aria_label(SharedString::from(title))
                            .child(field_label(title))
                            .children(group.into_iter().enumerate().map(|(at, row)| {
                                h_flex()
                                    .id(("privacy-flow", at))
                                    .role(gpui::Role::ListItem)
                                    .aria_label(SharedString::from(format!(
                                        "{}: {}, {}",
                                        row.function, row.data, row.destination
                                    )))
                                    .w_full()
                                    .items_start()
                                    .gap(space::MD)
                                    .py(space::XS)
                                    .border_b_1()
                                    .border_color(palette.border)
                                    .text_size(typography::SM)
                                    .child(div().w_1_3().child(row.function))
                                    .child(
                                        div()
                                            .w_1_3()
                                            .text_color(palette.muted_foreground)
                                            .child(row.data.clone()),
                                    )
                                    .child(div().flex_1().min_w_0().child(row.destination.clone()))
                            })),
                    );
                }
                let copy = report::as_text(&loaded.rows, loaded.local_only, privacy.private_on);
                list.child(muted(text::FLOWS_FOOTNOTE, cx))
                    .child(
                        h_flex().child(
                            controls::button("privacy-copy", Variant::Outline)
                                .label(text::FLOWS_COPY)
                                .icon(IconName::Copy)
                                .on_click(move |_, window, cx| {
                                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                        copy.clone(),
                                    ));
                                    window.push_notification(text::FLOWS_COPIED, cx);
                                }),
                        ),
                    )
                    .into_any_element()
            }
        };
        settings_section(
            "privacy-flows-section",
            Some(heading(text::FLOWS_TITLE, Level::Section).into_any_element()),
            Some(text::FLOWS_HELP),
            body,
            true,
            cx,
        )
    }

    fn privacy_retention(&self, cx: &mut Context<Self>) -> AnyElement {
        let privacy = &self.model.read(cx).settings.privacy;
        let saved = privacy.loaded.as_ref().and_then(|l| l.settings);
        let busy = privacy.busy;
        let mut body = v_flex().gap(space::LG).child(
            div()
                .id("privacy-retention-warning")
                .role(gpui::Role::Note)
                .aria_label(SharedString::from(text::RETENTION_WARNING))
                .w_full()
                .p(space::MD)
                .rounded(crate::theme::RADIUS)
                .border_1()
                .border_color(palette(cx).warning)
                .text_size(typography::SM)
                .child(text::RETENTION_WARNING),
        );
        if let Some(saved) = saved {
            let model = self.model.clone();
            body = body.child(choice(
                "privacy-dictation-audio",
                text::RETENTION_DICTATION,
                DICTATION.map(|(_, label)| label).to_vec(),
                DICTATION
                    .iter()
                    .position(|(keep, _)| *keep == saved.dictation_audio),
                move |index, window, cx| {
                    let keep = DICTATION[index].0;
                    if busy || keep == saved.dictation_audio {
                        return;
                    }
                    let edit = move |s: &mut PrivacySettings| s.dictation_audio = keep;
                    let model = model.clone();
                    if deletes_sooner(
                        AudioRetention::Dictation(saved.dictation_audio),
                        AudioRetention::Dictation(keep),
                    ) {
                        confirm_deletion(
                            text::CONFIRM_DICTATION,
                            move |cx| save(model.clone(), edit, cx),
                            window,
                            cx,
                        );
                    } else {
                        save(model, edit, cx);
                    }
                },
                cx,
            ));
            let model = self.model.clone();
            body = body.child(
                v_flex()
                    .gap(space::SM)
                    .child(choice(
                        "privacy-meeting-audio",
                        text::RETENTION_MEETING,
                        MEETING.map(|(_, label)| label).to_vec(),
                        MEETING
                            .iter()
                            .position(|(keep, _)| *keep == saved.meeting_audio),
                        move |index, window, cx| {
                            let keep = MEETING[index].0;
                            if busy || keep == saved.meeting_audio {
                                return;
                            }
                            let edit = move |s: &mut PrivacySettings| s.meeting_audio = keep;
                            let model = model.clone();
                            if deletes_sooner(
                                AudioRetention::Meeting(saved.meeting_audio),
                                AudioRetention::Meeting(keep),
                            ) {
                                confirm_deletion(
                                    text::CONFIRM_MEETING,
                                    move |cx| save(model.clone(), edit, cx),
                                    window,
                                    cx,
                                );
                            } else {
                                save(model, edit, cx);
                            }
                        },
                        cx,
                    ))
                    .child(muted(text::RETENTION_MEETING_HELP, cx)),
            );
        }
        settings_section(
            "privacy-retention",
            Some(heading(text::RETENTION_TITLE, Level::Section).into_any_element()),
            Some(text::RETENTION_HELP),
            body.into_any_element(),
            false,
            cx,
        )
    }

    fn privacy_link(&self, cx: &mut Context<Self>) -> AnyElement {
        settings_section(
            "privacy-link",
            Some(heading(text::LINK_TITLE, Level::Section).into_any_element()),
            Some(text::LINK_HELP),
            h_flex()
                .child(
                    controls::button("privacy-policy", Variant::Outline)
                        .label(text::LINK)
                        .icon(IconName::ExternalLink)
                        .on_click(|_, _, cx| cx.open_url(crate::about_dialog::PRIVACY_URL)),
                )
                .into_any_element(),
            false,
            cx,
        )
    }
}

/// A label above a segmented control.
fn choice(
    id: &'static str,
    label: &'static str,
    options: Vec<&'static str>,
    selected: Option<usize>,
    on_select: impl Fn(usize, &mut Window, &mut App) + 'static,
    cx: &App,
) -> impl IntoElement {
    v_flex()
        .gap(space::SM)
        .child(field_label(label))
        .child(h_flex().child(controls::segmented(
            id,
            label,
            options.into_iter().map(Segment::new).collect(),
            // An unknown value (hand-edited hours) marks nothing.
            selected.unwrap_or(usize::MAX),
            on_select,
            cx,
        )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_shorter_retention_asks_first() {
        use MeetingRetention as M;
        let asks =
            |from, to| deletes_sooner(AudioRetention::Meeting(from), AudioRetention::Meeting(to));
        assert!(asks(M::Never, M::Days30));
        assert!(asks(M::Days30, M::Days7));
        assert!(asks(M::Days7, M::Immediately));
        assert!(!asks(M::Days7, M::Days30));
        assert!(!asks(M::Immediately, M::Never));
    }

    #[test]
    fn a_choice_is_shown_before_it_is_read_back() {
        let mut model = PrivacyModel {
            loaded: Some(Loaded {
                settings: Some(PrivacySettings {
                    meeting_audio: MeetingRetention::Days7,
                    ..Default::default()
                }),
                local_only: false,
                rows: Vec::new(),
            }),
            ..Default::default()
        };
        model.apply(|s| s.meeting_audio = MeetingRetention::Never);
        let shown = model.loaded.and_then(|l| l.settings).unwrap();
        assert_eq!(shown.meeting_audio, MeetingRetention::Never);
        assert_eq!(model.reads, 1);
    }
}
