//! "Om Tingskriver" as a dialog over the current screen, and the update
//! dialog, as in the Tauri app (`frontend/src/components/Info.tsx`,
//! `About.tsx`, `UpdateDialog.tsx`, `UpdateNotification.tsx`).
//!
//! The Tauri layout comes first: logo mark, name, version, tagline, "Søg
//! efter opdateringer", "Det adskiller Tingskriver" and the footer links.
//! Below it, collapsed, is what only this app has: the build details with
//! the allowlisted diagnostics copy (`about::diagnostics`) and the bundled
//! legal documents.
//!
//! `Page::About` (`--page om`, the tray's "Om") is not a screen of its own:
//! the shell opens this dialog over the screen below it.

use std::cell::Cell;
use std::ops::Range;

use gpui::{
    div, prelude::*, relative, svg, AnyElement, App, Context, Entity, FocusHandle, FontWeight,
    HighlightStyle, InteractiveText, Role, ScrollHandle, SharedString, StyledText, UnderlineStyle,
    Window,
};
use gpui_component::{h_flex, v_flex, Icon, WindowExt};
use gpui_kit_assets::IconName;
use tingskriver_core::strings;
use tingskriver_core::updates::flow::Phase;

use crate::assets;
use crate::controls::{self, Variant};
use crate::theme::{self, about_dialog as size, icon_size, layout, space, typography};
use crate::ui::{palette, AppModel};
use crate::update_dialog::UpdateView;

const NOTICE_URL: &str = "https://github.com/mahope/tingskriver/blob/main/NOTICE.md";
const WEBSITE_URL: &str = "https://tingskriver.mahoje.dk";
const PRIVACY_URL: &str = "https://github.com/mahope/tingskriver/blob/main/PRIVACY_POLICY.md";
const CONTACT_URL: &str = "https://mahoje.dk";

/// The state of the About dialog. It lives as long as the window, so a
/// diagnostics copy that finishes after the dialog closed has somewhere to
/// report to.
pub(crate) struct AboutView {
    model: Entity<AppModel>,
    update: Entity<UpdateView>,
    _observer: gpui::Subscription,
    check_focus: FocusHandle,
    document_scroll: Vec<ScrollHandle>,
    diagnosis_status: Option<&'static str>,
    build_open: bool,
    legal_open: bool,
}

impl AboutView {
    pub(crate) fn new(
        model: Entity<AppModel>,
        update: Entity<UpdateView>,
        cx: &mut Context<Self>,
    ) -> Self {
        AboutView {
            _observer: cx.observe(&model, |_, _, cx| cx.notify()),
            model,
            update,
            check_focus: cx.focus_handle(),
            document_scroll: crate::about::DOCUMENTS
                .iter()
                .map(|_| ScrollHandle::new())
                .collect(),
            diagnosis_status: None,
            build_open: false,
            legal_open: false,
        }
    }

    /// Copy the allowlisted diagnostics (`about::diagnostics`).
    fn copy_diagnostics(&mut self, cx: &mut Context<Self>) {
        self.diagnosis_status = Some(strings::ABOUT_COPYING);
        cx.notify();
        let task = self
            .model
            .read(cx)
            .runtime
            .spawn(crate::about::diagnostics());
        cx.spawn(async move |this, cx| {
            let status = match task.await {
                Ok(report) => {
                    cx.update(|cx| cx.write_to_clipboard(gpui::ClipboardItem::new_string(report)));
                    strings::ABOUT_COPIED
                }
                Err(_) => strings::ABOUT_COPY_FAILED,
            };
            let _ = this.update(cx, |this, cx| {
                this.diagnosis_status = Some(status);
                cx.notify();
            });
        })
        .detach();
    }

    /// Logo, name, version, tagline and the update button (`About.tsx:51-91`).
    fn hero(&self, cx: &mut Context<Self>) -> AnyElement {
        let palette = palette(cx);
        let model = self.model.read(cx);
        let version = model.display_version;
        let phase = &model.update.phase;
        let checking = *phase == Phase::Checking;
        let waiting = phase.release().is_some();
        // The button says that it checks; before the first check there is
        // nothing to tell.
        let status = (!matches!(phase, Phase::Idle | Phase::Unavailable | Phase::Checking))
            .then(|| strings::updates::status(phase));
        let update = self.update.clone();
        v_flex()
            .items_center()
            .text_center()
            .child(
                svg()
                    .path(assets::LOGO_MARK)
                    .size(size::LOGO)
                    .mb(space::MD)
                    .text_color(palette.primary),
            )
            .child(
                div()
                    .font_family(typography::SERIF)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_size(typography::XL)
                    .line_height(relative(typography::LINE_HEIGHT_TIGHT))
                    .child(strings::APP_NAME),
            )
            .child(
                div()
                    .text_color(palette.muted_foreground)
                    .child(strings::version(version)),
            )
            .child(div().mt(space::SM).child(strings::ABOUT_TAGLINE))
            .child(
                div().mt(space::LG).child(
                    controls::button("about-check-updates", Variant::Outline)
                        .track_focus(&self.check_focus)
                        .self_center()
                        .when(!checking, |button| {
                            button.icon(Icon::from(IconName::CircleCheckBig).size(icon_size::SM))
                        })
                        .loading(checking)
                        .label(match (checking, waiting) {
                            (true, _) => strings::updates::CHECKING,
                            (_, true) => strings::updates::SHOW,
                            _ => strings::updates::CHECK,
                        })
                        .on_click(move |_, window, cx| {
                            update.update(cx, |view, cx| view.check(window, cx))
                        }),
                ),
            )
            .when_some(status, |hero, status| {
                hero.child(
                    div()
                        .id("about-update-status")
                        .role(Role::Status)
                        .aria_label(SharedString::from(status.clone()))
                        .mt(space::SM)
                        .text_color(if waiting {
                            palette.primary
                        } else {
                            palette.muted_foreground
                        })
                        .child(status),
                )
            })
            .into_any_element()
    }

    /// "Det adskiller Tingskriver" (`About.tsx:93-113`).
    fn features(&self, cx: &App) -> AnyElement {
        let palette = palette(cx);
        let pairs = [
            (strings::ABOUT_LOCAL_TITLE, strings::ABOUT_LOCAL_TEXT),
            (strings::ABOUT_MODEL_TITLE, strings::ABOUT_MODEL_TEXT),
            (strings::ABOUT_PRICE_TITLE, strings::ABOUT_PRICE_TEXT),
            (strings::ABOUT_MEETINGS_TITLE, strings::ABOUT_MEETINGS_TEXT),
        ];
        v_flex()
            .gap(space::MD)
            .child(
                div()
                    .font_family(typography::SERIF)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_size(typography::MD)
                    .line_height(relative(typography::LINE_HEIGHT_TIGHT))
                    .child(strings::ABOUT_DIFFERENT),
            )
            .children(pairs.into_iter().map(|(term, text)| {
                v_flex()
                    .child(div().font_weight(FontWeight::MEDIUM).child(term))
                    .child(div().text_color(palette.muted_foreground).child(text))
            }))
            .into_any_element()
    }

    /// The open source note and the links (`About.tsx:115-124`).
    fn footer(&self, cx: &App) -> AnyElement {
        let palette = palette(cx);
        let text = strings::ABOUT_OPEN_SOURCE;
        let notice: Option<Range<usize>> = text
            .find(strings::ABOUT_NOTICE_LINK)
            .map(|start| start..start + strings::ABOUT_NOTICE_LINK.len());
        let underline = HighlightStyle {
            underline: Some(UnderlineStyle {
                thickness: size::LINK_UNDERLINE,
                color: Some(palette.muted_foreground),
                wavy: false,
            }),
            ..Default::default()
        };
        let note = InteractiveText::new(
            "about-open-source",
            StyledText::new(text).with_highlights(notice.clone().map(|range| (range, underline))),
        )
        .on_click(notice.into_iter().collect(), |_, _, cx| {
            cx.open_url(NOTICE_URL)
        });
        v_flex()
            .items_center()
            .text_center()
            .gap(space::XS)
            .pt(space::MD)
            .border_t_1()
            .border_color(palette.border)
            .text_size(typography::XS)
            .text_color(palette.muted_foreground)
            .child(note)
            .child(
                h_flex()
                    .gap(space::XS)
                    .child(footer_link(
                        "about-website",
                        strings::ABOUT_WEBSITE,
                        WEBSITE_URL,
                        cx,
                    ))
                    .child(strings::ABOUT_LINK_SEPARATOR)
                    .child(footer_link(
                        "about-github",
                        strings::ABOUT_GITHUB,
                        crate::update::REPO_URL,
                        cx,
                    )),
            )
            .into_any_element()
    }

    /// A collapsed section header for what only this app has.
    fn disclosure(
        &self,
        id: &'static str,
        title: &'static str,
        open: bool,
        toggle: fn(&mut Self),
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = palette(cx);
        h_flex()
            .id(id)
            .role(Role::Button)
            .tab_index(0)
            .aria_label(title)
            .aria_expanded(open)
            .min_h(layout::CONTROL_HEIGHT)
            .px(space::SM)
            .gap(space::SM)
            .rounded(theme::RADIUS)
            .border_1()
            .border_color(gpui::transparent_black())
            .cursor_pointer()
            .hover(|style| style.bg(palette.accent))
            .focus_visible(|style| style.border_color(palette.ring))
            .child(
                Icon::from(if open {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                })
                .size(icon_size::SM)
                .text_color(palette.muted_foreground),
            )
            .child(div().font_weight(FontWeight::MEDIUM).child(title))
            .on_click(cx.listener(move |this, _, _, cx| {
                toggle(this);
                cx.notify();
            }))
            .into_any_element()
    }

    /// Version, build date, commit, channel, platform, update status and
    /// "Kopiér diagnoseoplysninger".
    fn build_details(&self, cx: &mut Context<Self>) -> AnyElement {
        let palette = palette(cx);
        let metadata = self
            .model
            .read(cx)
            .about_metadata
            .clone()
            .unwrap_or_else(crate::about::metadata);
        v_flex()
            .gap(space::MD)
            .px(space::SM)
            .pb(space::SM)
            .child(div().text_color(palette.muted_foreground).child(metadata))
            .child(
                v_flex()
                    .child(
                        div()
                            .font_weight(FontWeight::MEDIUM)
                            .child(strings::ABOUT_UPDATES),
                    )
                    .child(
                        div()
                            .text_color(palette.muted_foreground)
                            .child(strings::updates::status(&self.model.read(cx).update.phase)),
                    ),
            )
            .child(
                controls::button("about-copy", Variant::Outline)
                    .label(strings::ABOUT_COPY)
                    .loading(self.diagnosis_status == Some(strings::ABOUT_COPYING))
                    .on_click(cx.listener(|this, _, _, cx| this.copy_diagnostics(cx))),
            )
            .when_some(self.diagnosis_status, |body, status| {
                body.child(
                    div()
                        .id("about-copy-status")
                        .role(Role::Status)
                        .child(status),
                )
            })
            .into_any_element()
    }

    /// The bundled licence, third-party licences, notice and privacy
    /// policy, each in its own scroll box, and the contact link.
    fn legal(&self, cx: &mut Context<Self>) -> AnyElement {
        let palette = palette(cx);
        v_flex()
            .gap(space::LG)
            .px(space::SM)
            .pb(space::SM)
            .child(
                h_flex()
                    .gap(space::SM)
                    .flex_wrap()
                    .child(
                        controls::small_button("about-privacy", Variant::Outline)
                            .label(strings::ABOUT_PRIVACY)
                            .on_click(|_, _, cx| cx.open_url(PRIVACY_URL)),
                    )
                    .child(
                        controls::small_button("about-contact", Variant::Outline)
                            .label(strings::ABOUT_CONTACT)
                            .on_click(|_, _, cx| cx.open_url(CONTACT_URL)),
                    ),
            )
            .children(
                crate::about::DOCUMENTS
                    .iter()
                    .enumerate()
                    .map(|(index, (title, text))| {
                        v_flex()
                            .gap(space::XS)
                            .child(div().font_weight(FontWeight::MEDIUM).child(*title))
                            .child(
                                div()
                                    .id(("about-document", index))
                                    .h(size::DOCUMENT_HEIGHT)
                                    .flex_shrink_0()
                                    .p(space::MD)
                                    .rounded(theme::RADIUS)
                                    .border_1()
                                    .border_color(palette.border)
                                    .bg(palette.card)
                                    .text_size(typography::XS)
                                    .text_color(palette.card_foreground)
                                    .overflow_y_scroll()
                                    .track_scroll(&self.document_scroll[index])
                                    .on_key_down(cx.listener(
                                        move |this, event: &gpui::KeyDownEvent, _, cx| {
                                            let scroll = &this.document_scroll[index];
                                            if controls::scroll_by_key(scroll, event) {
                                                cx.stop_propagation();
                                                cx.notify();
                                            }
                                        },
                                    ))
                                    .tab_index(0)
                                    .role(Role::Document)
                                    .aria_label(*title)
                                    .child(text.to_string()),
                            )
                    }),
            )
            .into_any_element()
    }
}

impl Render for AboutView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = palette(cx);
        let max_height = window.viewport_size().height * size::MAX_HEIGHT_FRACTION;
        let extras = v_flex()
            .gap(space::XS)
            .pt(space::MD)
            .border_t_1()
            .border_color(palette.border)
            .child(self.disclosure(
                "about-build-toggle",
                strings::ABOUT_BUILD_DETAILS,
                self.build_open,
                |this| this.build_open = !this.build_open,
                cx,
            ))
            .when(self.build_open, |this| this.child(self.build_details(cx)))
            .child(self.disclosure(
                "about-legal-toggle",
                strings::ABOUT_LEGAL,
                self.legal_open,
                |this| this.legal_open = !this.legal_open,
                cx,
            ))
            .when(self.legal_open, |this| this.child(self.legal(cx)));
        v_flex()
            .id("about-dialog")
            .key_context(controls::DIALOG_BUTTONS)
            .aria_label(SharedString::from(strings::ABOUT_APP))
            .w_full()
            .max_h(max_height)
            .overflow_y_scroll()
            .p(space::LG)
            .gap(space::XL)
            .font_family(typography::SANS)
            .text_size(typography::SM)
            .line_height(relative(typography::LINE_HEIGHT))
            .text_color(palette.foreground)
            .child(self.hero(cx))
            .child(self.features(cx))
            .child(self.footer(cx))
            .child(extras)
    }
}

/// An underlined footer link, 12 px muted (`underline hover:text-foreground`).
fn footer_link(
    id: &'static str,
    label: &'static str,
    url: &'static str,
    cx: &App,
) -> impl IntoElement {
    let palette = palette(cx);
    div()
        .id(id)
        .role(Role::Link)
        .tab_index(0)
        .aria_label(label)
        .underline()
        .rounded(theme::RADIUS_SM)
        .cursor_pointer()
        .hover(|style| style.text_color(palette.foreground))
        .focus_visible(|style| style.text_color(palette.foreground).bg(palette.accent))
        .on_click(move |_, _, cx| cx.open_url(url))
        .child(label)
}

/// Open "Om Tingskriver" over the current screen; does nothing while
/// another dialog is open.
pub(crate) fn open_about(view: Entity<AboutView>, window: &mut Window, cx: &mut App) {
    if window.has_active_dialog(cx) {
        return;
    }
    let focus = view.read(cx).check_focus.clone();
    let first = Cell::new(true);
    window.open_dialog(cx, move |dialog, window, cx| {
        if first.replace(false) {
            focus.focus(window, cx);
        }
        dialog
            .w(size::WIDTH)
            .p(space::XL)
            .centered()
            .child(view.clone())
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_notice_link_points_into_the_open_source_note() {
        let start = strings::ABOUT_OPEN_SOURCE
            .find(strings::ABOUT_NOTICE_LINK)
            .expect("the note names NOTICE.md");
        assert!(start > 0);
    }
}
