//! Indstillinger > Generelt > Opdateringer (issue #170): where the updater
//! is, automatic checks, how often, and the channel. Tauri has no such
//! section; it uses the building blocks of the others.

use gpui::{div, prelude::*, AnyElement, App, Context, Entity, Role, SharedString};
use gpui_component::{h_flex, v_flex, Disableable, Icon};
use gpui_kit_assets::IconName;
use tingskriver_core::strings::updates as text;
use tingskriver_core::updates::flow::Phase;
use tingskriver_core::updates::settings::{Channel, Frequency, UpdateSettings};

use super::settings::{alert, field_label, switch_row};
use crate::controls::{self, Segment, Variant};
use crate::theme::{icon_size, space, typography};
use crate::ui::{muted, palette, AppModel, Shell};

impl Shell {
    pub(super) fn update_settings(&self, cx: &mut Context<Self>) -> AnyElement {
        let version = self.model.read(cx).display_version;
        let update = &self.model.read(cx).update;
        let settings = update.settings.clone();
        let phase = update.phase.clone();
        let problem = if update.save_failed {
            Some(text::SETTINGS_SAVE_FAILED)
        } else {
            update.unreadable.then_some(text::SETTINGS_LOAD_FAILED)
        };
        let status = text::status(&phase);
        let checking = phase == Phase::Checking;
        let waiting = phase.release().is_some();
        let view = self.update.clone();
        let button = controls::button("settings-update-check", Variant::Outline)
            .label(match (checking, waiting) {
                (true, _) => text::CHECKING,
                (_, true) => text::SHOW,
                _ => text::CHECK,
            })
            .loading(checking)
            .when(!checking, |button| {
                button.icon(
                    Icon::from(if waiting {
                        IconName::Download
                    } else {
                        IconName::CircleCheckBig
                    })
                    .size(icon_size::SM),
                )
            })
            .disabled(phase == Phase::Unavailable)
            .on_click(move |_, window, cx| view.update(cx, |view, cx| view.check(window, cx)));

        let (automatic, frequency, channel) =
            (self.model.clone(), self.model.clone(), self.model.clone());
        let chosen_frequency = settings.frequency;
        let chosen_channel = crate::update::effective_channel(settings.channel, version);
        v_flex()
            .gap(space::XL)
            .child(
                v_flex()
                    .gap(space::MD)
                    .child(
                        div()
                            .id("settings-update-status")
                            .role(Role::Status)
                            .aria_label(SharedString::from(status.clone()))
                            .text_size(typography::SM)
                            .when(waiting, |this| this.text_color(palette(cx).primary))
                            .when(!waiting, |this| {
                                this.text_color(palette(cx).muted_foreground)
                            })
                            .child(status),
                    )
                    .child(button),
            )
            .child(switch_row(
                "update-automatic",
                text::SETTINGS_AUTOMATIC,
                Some(text::SETTINGS_AUTOMATIC_HINT),
                controls::switch("update-automatic-switch")
                    .checked(settings.automatic)
                    .accessibility_label(text::SETTINGS_AUTOMATIC)
                    .on_click(move |value, _, cx| {
                        let value = *value;
                        save(&automatic, move |s| s.automatic = value, cx)
                    }),
                cx,
            ))
            // Only meaningful while automatic checks are on.
            .when(settings.automatic, |this| {
                this.child(choice(
                    text::SETTINGS_FREQUENCY,
                    text::SETTINGS_FREQUENCY_HELP,
                    controls::segmented(
                        "update-frequency",
                        text::SETTINGS_FREQUENCY,
                        Frequency::ALL
                            .iter()
                            .map(|f| Segment::new(text::frequency(*f)))
                            .collect(),
                        position(&Frequency::ALL, chosen_frequency),
                        move |index, _, cx| {
                            save(&frequency, move |s| s.frequency = Frequency::ALL[index], cx)
                        },
                        cx,
                    ),
                    cx,
                ))
            })
            .child(choice(
                text::SETTINGS_CHANNEL,
                text::SETTINGS_CHANNEL_HELP,
                controls::segmented(
                    "update-channel",
                    text::SETTINGS_CHANNEL,
                    Channel::ALL
                        .iter()
                        .map(|c| Segment::new(text::channel(*c)))
                        .collect(),
                    position(&Channel::ALL, chosen_channel),
                    move |index, _, cx| {
                        save(&channel, move |s| s.channel = Some(Channel::ALL[index]), cx)
                    },
                    cx,
                ),
                cx,
            ))
            .children(problem.map(|problem| alert("update-settings-error", problem, cx)))
            .into_any_element()
    }
}

fn position<T: PartialEq>(all: &[T], chosen: T) -> usize {
    all.iter().position(|item| *item == chosen).unwrap_or(0)
}

/// A name, a segmented control and its help line.
fn choice(
    label: &'static str,
    help: &'static str,
    control: impl IntoElement,
    cx: &App,
) -> impl IntoElement {
    v_flex()
        .gap(space::SM)
        .child(field_label(label))
        .child(h_flex().child(control))
        .child(muted(help, cx))
}

/// Show the choice at once and save it in the background. A failed save puts
/// back what is on the disk and says so.
fn save(
    model: &Entity<AppModel>,
    change: impl Fn(&mut UpdateSettings) + Send + 'static,
    cx: &mut App,
) {
    let (runtime, dir) = model.update(cx, |model, cx| {
        change(&mut model.update.settings);
        model.update.save_failed = false;
        cx.notify();
        (model.runtime.clone(), model.app_data_dir.clone())
    });
    let task = runtime.spawn_blocking(move || {
        let dir = dir.ok_or_else(|| "no application data folder".to_string())?;
        crate::update::change_settings(&dir, change).map_err(|error| {
            log::warn!("The update settings could not be saved: {error}");
            error
        })
    });
    let model = model.clone();
    cx.spawn(async move |cx| {
        let result = task.await.unwrap_or_else(|error| Err(error.to_string()));
        model.update(cx, |model, cx| {
            match result {
                Ok(_) => model.update.unreadable = false,
                Err(_) => {
                    let phase = std::mem::take(&mut model.update.phase);
                    let dir = model.app_data_dir.clone();
                    model.update = crate::update_dialog::UpdateModel {
                        phase,
                        save_failed: true,
                        ..crate::update_dialog::UpdateModel::load(dir.as_deref())
                    };
                }
            }
            cx.notify();
        });
    })
    .detach();
}
