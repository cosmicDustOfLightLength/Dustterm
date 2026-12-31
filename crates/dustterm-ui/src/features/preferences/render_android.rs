//! Settings of phones with Android.

use std::time::Duration;

use dustterm_application::connections::android::AdbProgram;
use gpui_kit::{
    ClickEvent, Context, IntoElement, PathPromptOptions, SharedString,
    assets::IconName,
    component::{
        Disableable as _, Sizable as _,
        button::Button,
    },
    div,
    prelude::*,
    px,
};

use crate::theme::ThemeTokens;

use super::{
    layout::{
        settings_block, settings_field, settings_group, settings_group_body, settings_page_header,
        settings_scroll_page,
    },
    panel::{PreferencesPanel, PreferencesSection},
    render_serial_ports::{lamp_blink_card, program_group_fields},
    render_settings::settings_input,
    render_terminal::{PolicySwitchSpec, policy_switch},
};

const DOWNLOAD_PAGE: &str = "https://developer.android.com/tools/releases/platform-tools";
const PAUSE: Duration = Duration::from_secs(1);

/// The line under the path: which adb is used, or what is wrong.
fn adb_note(adb: Option<&Option<AdbProgram>>, configured: bool) -> (SharedString, bool) {
    match adb {
        None => (crate::locale::text("Looking for adb…"), true),
        Some(None) if configured => (crate::locale::text("There is no adb in this place"), false),
        Some(None) => (crate::locale::text("adb was not found on this computer"), false),
        Some(Some(AdbProgram { path, version })) => {
            let path = path.display();
            match version {
                Some(version) => (
                    crate::locale::text(format!("Found: {path} (version {version})")),
                    true,
                ),
                None => (
                    crate::locale::text(format!("This file does not work as adb: {path}")),
                    false,
                ),
            }
        }
    }
}

impl PreferencesPanel {
    /// Looks for `adb` again while its page is open, so a new installation shows up by itself.
    pub(crate) fn watch_adb(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                let Ok(wanted) = this.update(cx, |panel, _| {
                    let service = panel.host_management.as_ref()?.android_devices()?.clone();
                    let path = panel.settings.as_ref()?.value().android.adb_path.clone();
                    (panel.section == PreferencesSection::Android)
                        .then(|| (panel.executor.clone(), service, path))
                }) else {
                    return;
                };
                if let Some((executor, service, path)) = wanted {
                    let path = path.trim().trim_matches('"').trim().to_owned();
                    let found = executor
                        .run(move |_| async move { Ok(service.check(&path).await) })
                        .await;
                    if let Ok(found) = found {
                        let _ = this.update(cx, |panel, cx| {
                            if panel.adb.as_ref() != Some(&found) {
                                panel.adb = Some(found);
                                cx.notify();
                            }
                        });
                    }
                }
                cx.background_executor().timer(PAUSE).await;
            }
        })
        .detach();
    }

    fn choose_adb(&mut self, cx: &mut Context<Self>) {
        if self.settings_controls_locked() {
            return;
        }
        let selected = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(crate::locale::text("Choose the adb program")),
        });
        cx.spawn(async move |this, cx| {
            let selection = selected.await;
            let _ = this.update_in(cx, |panel, window, cx| {
                let paths = match selection {
                    Ok(Ok(paths)) => paths,
                    _ => {
                        panel.status = Some(crate::locale::text(
                            "The system file picker is unavailable. Check the desktop file picker service.",
                        ).to_string());
                        panel.status_is_error = true;
                        cx.notify();
                        return;
                    }
                };
                let Some(path) = paths
                    .and_then(|paths| paths.into_iter().next())
                    .and_then(|path| path.to_str().map(str::to_owned))
                else {
                    return;
                };
                panel.settings_inputs.adb_path.update(cx, |input, cx| {
                    input.set_value(path.clone(), window, cx);
                });
                panel.edit_settings(|settings| settings.android.adb_path = path, cx);
            });
        })
        .detach();
    }

    pub(super) fn render_android(
        &mut self,
        theme: ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let Some(settings) = self
            .settings
            .as_ref()
            .map(|draft| draft.value().android.clone())
        else {
            return self.render_settings_loading(theme).into_any_element();
        };
        self.lamp_preview
            .update(cx, |preview, _| preview.set_blink(settings.lamp_blink));
        let locked = self.settings_controls_locked();
        let (note, fine) = adb_note(self.adb.as_ref(), !settings.adb_path.trim().is_empty());
        let program = self
            .adb
            .as_ref()
            .and_then(Option::as_ref)
            .map(|adb| adb.path.clone());
        let path = div()
            .w_full()
            .min_w(px(0.))
            .flex()
            .items_center()
            .gap(theme.metrics.gap)
            .child(
                gpui_kit::Styled::h(
                    settings_input(&self.settings_inputs.adb_path, theme),
                    theme.metrics.control_height,
                )
                .disabled(locked)
                .w_full()
                .min_w(px(0.)),
            )
            .child(
                Button::new("preferences-choose-adb")
                    .compact()
                    .outline()
                    .flex_shrink_0()
                    .h(theme.metrics.control_height)
                    .label(crate::locale::text("Browse"))
                    .icon(IconName::FolderOpen)
                    .disabled(locked)
                    .on_click(cx.listener(|panel, _: &ClickEvent, _, cx| panel.choose_adb(cx))),
            );
        let note = div()
            .w_full()
            .min_w(px(0.))
            .flex()
            .items_center()
            .gap(theme.metrics.gap)
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .text_size(theme.text_xs)
                    .text_color(if fine { theme.muted } else { theme.warning })
                    .child(note),
            )
            .when_some(program, |row, program| {
                row.child(
                    Button::new("preferences-open-adb-folder")
                        .small()
                        .outline()
                        .flex_shrink_0()
                        .label(crate::locale::text("Open folder"))
                        .icon(IconName::FolderOpen)
                        .on_click(move |_: &ClickEvent, _, cx| cx.reveal_path(&program)),
                )
            })
            .when(!fine, |row| {
                row.child(
                    Button::new("preferences-download-adb")
                        .small()
                        .outline()
                        .flex_shrink_0()
                        .label(crate::locale::text("Download from Google"))
                        .icon(IconName::ExternalLink)
                        .on_click(|_: &ClickEvent, _, cx| cx.open_url(DOWNLOAD_PAGE)),
                )
            });
        settings_scroll_page("settings-android", &self.content_scroll, theme)
            .child(
                settings_block()
                    .gap(theme.metrics.section_gap)
                    .id("settings-android-panel")
                    .child(settings_page_header(
                        crate::locale::text("Android phones"),
                        Some(crate::locale::text(
                            "Open a terminal on a phone connected with a cable or over Wi-Fi.",
                        )),
                        None,
                        theme,
                    ))
                    .child(settings_group(theme).child(policy_switch(
                        PolicySwitchSpec {
                            id: "android-show-devices",
                            label: crate::locale::text("Show Android phones"),
                            description: Some(crate::locale::text(
                                "Adds the group Android phones to the host list. Double-click a phone to open adb shell. USB debugging has to be on in the phone.",
                            )),
                            checked: settings.show_devices,
                            disabled: locked,
                            divider: false,
                        },
                        theme,
                        cx.listener(|panel, enabled: &bool, _, cx| {
                            panel.edit_settings(
                                |settings| settings.android.show_devices = *enabled,
                                cx,
                            );
                        }),
                    )).when(settings.show_devices, |card| {
                        card.child(program_group_fields(
                            &self.settings_inputs.android_group_name,
                            &self.settings_inputs.android_group_icon,
                            locked,
                            theme,
                        ))
                    }).child(policy_switch(
                        PolicySwitchSpec {
                            id: "android-data-rate",
                            label: crate::locale::text("Show the data rate"),
                            description: Some(crate::locale::text(
                                "Shows how fast data passes right now next to the RX and TX lamps of a phone with an open terminal.",
                            )),
                            checked: settings.show_data_rate,
                            disabled: locked,
                            divider: true,
                        },
                        theme,
                        cx.listener(|panel, enabled: &bool, _, cx| {
                            panel.edit_settings(
                                |settings| settings.android.show_data_rate = *enabled,
                                cx,
                            );
                        }),
                    )))
                    .child(lamp_blink_card(
                        &self.lamp_preview,
                        &self.settings_inputs.android_lamp_blink,
                        locked,
                        theme,
                    ))
                    .child(
                        settings_group(theme).child(
                            settings_group_body(theme)
                                .child(settings_field(
                                    crate::locale::text("Path of adb"),
                                    path,
                                    Some(crate::locale::text(
                                        "Leave it empty to look next to Dustterm, in PATH and in the Android Studio folder. Use the same adb as your other programs, because different versions interrupt each other.",
                                    )),
                                    theme,
                                ))
                                .child(note),
                        ),
                    ),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_note_tells_which_adb_is_used_or_what_is_wrong() {
        let program = |version: Option<&str>| {
            Some(AdbProgram {
                path: "/tools/adb".into(),
                version: version.map(str::to_owned),
            })
        };
        assert_eq!(
            adb_note(Some(&program(Some("36.0.0"))), false),
            ("Found: /tools/adb (version 36.0.0)".into(), true)
        );
        assert!(!adb_note(Some(&program(None)), true).1);
        assert!(!adb_note(Some(&None), false).1);
        assert_ne!(adb_note(Some(&None), false).0, adb_note(Some(&None), true).0);
    }
}
