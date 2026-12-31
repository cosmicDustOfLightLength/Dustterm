//! The group of phones that `adb` sees: it fills and empties itself and is never saved.

use std::{sync::Arc, time::Duration};

use dustterm_application::{
    connections::{
        android::{AndroidDevice, AndroidDeviceService, AndroidDeviceState, android_device_serial},
        management::HostGroup,
    },
    preferences::settings::AndroidSettings,
    sessions::SerialTraffic,
    workspace::WorkspaceTargetRef,
};
use gpui_kit::{
    ClickEvent, ClipboardItem, Context, Hsla, SharedString, Window,
    assets::IconName,
    component::{
        Icon,
        menu::{ContextMenuExt as _, PopupMenuItem},
    },
    div,
    prelude::*,
    px,
};

use super::serial_lamps::name_with_lamps;
use super::host_navigation::{
    HostNavigation, HostNavigationEvent, HostNavigationLayoutMetrics, NavigationFeedback,
    host_dot, open_tab_mark, host_row_icon_container, is_open_gesture,
    navigation_row_button,
};
use crate::{features::workspace_controller::WorkspaceSplitTargetOption, theme::ThemeTokens};

pub(super) const ANDROID_GROUP_ID: &str = "dustterm.android-phones";
pub(super) const ANDROID_GROUP_COLLAPSED: &str = "dustterm.android-phones.collapsed";
const PAUSE: Duration = Duration::from_secs(1);

#[derive(Default)]
pub(super) struct AndroidGroup {
    settings: AndroidSettings,
    devices: Vec<AndroidDevice>,
    /// Why the last listing failed.
    problem: Option<&'static str>,
}

impl AndroidGroup {
    pub(super) fn group_name(&self) -> gpui_kit::SharedString {
        super::host_icon_select::program_group_name(&self.settings.group_name, "Android phones")
    }

    pub(super) fn group_icon(&self) -> Option<String> {
        Some(self.settings.group_icon.clone()).filter(|icon| !icon.is_empty())
    }

    pub(super) fn pinned(&self) -> bool {
        self.settings.group_pinned
    }

    pub(super) fn lamp_blink(&self) -> u64 {
        self.settings.lamp_blink.into()
    }

    pub(super) fn shows_data_rate(&self) -> bool {
        self.settings.show_data_rate
    }

    pub(super) fn visible(&self) -> bool {
        self.settings.show_devices
    }

    pub(super) fn filtered(&self, query: &str) -> Vec<AndroidDevice> {
        let query = query.trim().to_lowercase();
        self.devices
            .iter()
            .filter(|device| {
                self.visible()
                    && (device.name().to_lowercase().contains(&query)
                        || device.serial.to_lowercase().contains(&query))
            })
            .cloned()
            .collect()
    }

    pub(super) fn empty_note(&self) -> SharedString {
        crate::locale::text(self.problem.unwrap_or("No phone is connected"))
    }

    /// Name of a phone; one that is not connected now has only its serial number.
    pub(super) fn name_of(&self, id: &str) -> Option<SharedString> {
        let serial = android_device_serial(id)?;
        let device = self.devices.iter().find(|device| device.serial == serial);
        Some(device.map_or(serial.clone(), |device| device.name().to_owned()).into())
    }

    pub(super) fn split_targets(&self, query: &str) -> Vec<WorkspaceSplitTargetOption> {
        self.filtered(query)
            .into_iter()
            .filter(|device| device.state == AndroidDeviceState::Ready)
            .filter_map(|device| {
                Some(WorkspaceSplitTargetOption {
                    target: WorkspaceTargetRef::Local {
                        profile_id: Some(device.id()?.as_str().to_owned()),
                    },
                    title: device.name().to_owned(),
                    detail: Some(format!("adb · {}", device.serial)),
                    group_id: Some(ANDROID_GROUP_ID.to_owned()),
                })
            })
            .collect()
    }

    pub(super) fn as_group(&self) -> Option<HostGroup> {
        (self.visible() && !self.devices.is_empty()).then(|| HostGroup {
            id: ANDROID_GROUP_ID.to_owned(),
            name: self.group_name().to_string(),
            icon: self.group_icon(),
            sort_order: i64::MIN,
            created_at: String::new(),
            updated_at: String::new(),
        })
    }
}

/// What to tell about a phone whose terminal cannot be opened.
fn state_note(state: AndroidDeviceState) -> Option<&'static str> {
    match state {
        AndroidDeviceState::Ready => None,
        AndroidDeviceState::Unauthorized => Some("Allow USB debugging on the phone"),
        AndroidDeviceState::NoPermission => Some("No permission to use the USB device"),
        AndroidDeviceState::Offline => Some("The phone does not answer"),
    }
}

impl HostNavigation {
    pub(crate) fn set_android_settings(
        &mut self,
        settings: &AndroidSettings,
        cx: &mut Context<Self>,
    ) {
        if self.android.settings == *settings {
            return;
        }
        let before = std::mem::replace(&mut self.android.settings, settings.clone());
        if before.show_devices != settings.show_devices || before.adb_path != settings.adb_path {
            // Another adb can see other phones.
            self.android.devices.clear();
            self.android.problem = None;
        }
        if let Some(service) = self.hosts.android_devices() {
            service.set_settings(settings.clone());
        }
        cx.notify();
    }

    pub(crate) fn watch_android_devices(
        &mut self,
        service: Arc<AndroidDeviceService>,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            loop {
                let Ok(executor) = this.update(cx, |navigation, _| {
                    navigation.android.visible().then(|| navigation.executor.clone())
                }) else {
                    return;
                };
                if let Some(executor) = executor {
                    let service = service.clone();
                    let devices = executor
                        .run(move |cancel| async move { service.list(cancel).await })
                        .await;
                    let _ = this.update(cx, |navigation, cx| match devices {
                        Ok(devices) => navigation.set_android_devices(devices, None, cx),
                        Err(error) => {
                            let problem = error.public_message();
                            navigation.set_android_devices(Vec::new(), Some(problem), cx);
                        }
                    });
                }
                cx.background_executor().timer(PAUSE).await;
            }
        })
        .detach();
    }

    /// Traffic of the phones that have an open terminal, by the identifier of the phone.
    pub(super) fn android_traffic(&self) -> Vec<(String, SerialTraffic)> {
        let Some(service) = self.hosts.android_devices().filter(|_| self.android.visible()) else {
            return Vec::new();
        };
        self.android
            .devices
            .iter()
            .filter_map(|device| {
                let traffic = service.traffic(&device.serial)?;
                Some((device.id()?.as_str().to_owned(), traffic))
            })
            .collect()
    }

    fn set_android_devices(
        &mut self,
        mut devices: Vec<AndroidDevice>,
        problem: Option<&'static str>,
        cx: &mut Context<Self>,
    ) {
        devices.sort_by(|left, right| {
            let waiting = |device: &AndroidDevice| device.state != AndroidDeviceState::Ready;
            (waiting(left), left.name(), &left.serial)
                .cmp(&(waiting(right), right.name(), &right.serial))
        });
        if self.android.devices == devices && self.android.problem == problem {
            return;
        }
        self.android.devices = devices;
        self.android.problem = problem;
        cx.notify();
    }

    fn open_android_shell(
        &mut self,
        device: &AndroidDevice,
        new_tab: bool,
        cx: &mut Context<Self>,
    ) {
        if let Some(note) = state_note(device.state) {
            self.feedback = Some(NavigationFeedback {
                message: crate::locale::text(note).to_string(),
                is_error: true,
            });
            cx.notify();
            return;
        }
        if let Some(id) = device.id() {
            cx.emit(HostNavigationEvent::LocalProfileConnectRequested {
                profile_id: id.as_str().to_owned(),
                new_tab,
            });
        }
    }
}

fn state_color(state: AndroidDeviceState, theme: ThemeTokens) -> Hsla {
    match state {
        AndroidDeviceState::Ready => theme.success,
        AndroidDeviceState::Unauthorized | AndroidDeviceState::NoPermission => theme.warning,
        AndroidDeviceState::Offline => theme.error,
    }
}

pub(super) fn android_row(
    navigation: &HostNavigation,
    device: AndroidDevice,
    theme: ThemeTokens,
    metrics: HostNavigationLayoutMetrics,
    window: &mut Window,
    cx: &mut Context<HostNavigation>,
) -> gpui_kit::AnyElement {
    let id = device
        .id()
        .map_or_else(|| device.serial.clone(), |id| id.as_str().to_owned());
    let focus_handle = window
        .use_keyed_state(format!("host-navigation-phone-focus-{id}"), cx, |_, cx| {
            cx.focus_handle()
        })
        .read(cx)
        .clone();
    let selected = navigation.selected_profile.as_deref() == Some(id.as_str());
    let ready = device.state == AndroidDeviceState::Ready;
    let detail = match state_note(device.state) {
        Some(note) => crate::locale::text(note),
        None => device.serial.clone().into(),
    };
    let lamps =
        ready.then(|| (navigation.phone_lamps.of(&id), navigation.phone_rates.of(&id)));
    let color = state_color(device.state, theme);
    let entity = cx.entity().clone();
    let clicked = device.clone();
    navigation_row_button(
        format!("host-navigation-phone-{id}"),
        selected,
        theme,
        metrics,
    )
    .track_focus(&focus_handle)
    .child(
        host_row_icon_container(selected, ready, theme, metrics)
            .relative()
            .child(Icon::new(IconName::Smartphone).size(theme.metrics.icon_size))
            .child(host_dot(color, selected, theme))
            .children(
                navigation
                    .open_tab_icon(&id)
                    .map(|icon| open_tab_mark(icon, selected, theme)),
            ),
    )
    .child(
        div()
            .flex_1()
            .min_w(px(0.))
            .flex()
            .flex_col()
            .items_start()
            .child(
                div()
                    .w_full()
                    .text_color(theme.foreground)
                    .child(name_with_lamps(device.name().to_owned(), lamps, theme, window)),
            )
            .child(
                div()
                    .w_full()
                    .min_w(px(0.))
                    .truncate()
                    .text_size(theme.text_xs)
                    .text_color(if ready { theme.subtle } else { theme.warning })
                    .child(detail.clone()),
            ),
    )
    .accessibility_label(format!("{}, {detail}", device.name()))
    .tooltip(format!("{} · {detail}", device.name()))
    .on_click(cx.listener(move |navigation, event: &ClickEvent, window, cx| {
        if is_open_gesture(event) {
            navigation.open_android_shell(&clicked, false, cx);
        } else if event.click_count() == 1 {
            window.focus(&focus_handle, cx);
            navigation.selected_profile = Some(id.clone());
            navigation.selected_host = None;
            navigation.feedback = None;
            cx.emit(HostNavigationEvent::LocalProfileSelected {
                profile_id: id.clone(),
            });
            cx.notify();
        }
    }))
    .context_menu(move |menu, _, _| {
        let (entity, opened) = (entity.clone(), device.clone());
        let serial = device.serial.clone();
        menu.item(
            PopupMenuItem::new(crate::locale::text("Open terminal"))
                .icon(IconName::Terminal)
                .on_click(move |_, _, app| {
                    entity.update(app, |navigation, cx| {
                        navigation.open_android_shell(&opened, true, cx)
                    });
                }),
        )
        .item(
            PopupMenuItem::new(crate::locale::text("Copy serial number"))
                .icon(IconName::Copy)
                .on_click(move |_, _, app| {
                    app.write_to_clipboard(ClipboardItem::new_string(serial.clone()));
                }),
        )
    })
    .into_any_element()
}
