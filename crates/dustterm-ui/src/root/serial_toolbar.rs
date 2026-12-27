//! Serial toolbar bound to the real device; it shows confirmed state only.

use std::{collections::HashMap, sync::Arc};

use gpui_kit::{
    AnyElement, AppContext as _, Context, Entity, IntoElement as _, ParentElement as _,
    Styled as _, Subscription, Window, component::button::Button, div, prelude::FluentBuilder as _,
};
use dustterm_application::sessions::{SerialDebugControl, SerialDebugSnapshot, UiSessionBinding};
use dustterm_application::{
    connections::serial_port_hosts::serial_port_name, workspace::WorkspaceTargetRef,
};
use dustterm_domain::{identity::SessionId, sessions::SerialLineControl};

use super::RootView;
use crate::features::serial_toolbar::{SerialDebugToolbar, SerialToolbarEvent};
use crate::theme::ThemeTokens;

pub(super) struct BoundSerialToolbar {
    binding: UiSessionBinding,
    control: Arc<dyn SerialDebugControl>,
    toolbar: Entity<SerialDebugToolbar>,
    visible: bool,
    pending: Option<u64>,
    _subscription: Subscription,
}

#[derive(Default)]
pub(super) struct SerialRequests {
    next_id: u64,
    pending: HashMap<(SessionId, u64), u64>,
}

impl SerialRequests {
    fn begin(&mut self, binding: &UiSessionBinding) -> Option<u64> {
        let slot = self
            .pending
            .entry((binding.session_id.clone(), binding.session_generation));
        let std::collections::hash_map::Entry::Vacant(slot) = slot else {
            return None;
        };
        self.next_id = self.next_id.wrapping_add(1).max(1);
        slot.insert(self.next_id);
        Some(self.next_id)
    }

    fn finish(
        &mut self,
        binding: &UiSessionBinding,
        request_id: u64,
        toolbar_request: Option<u64>,
    ) -> Option<bool> {
        let key = (binding.session_id.clone(), binding.session_generation);
        if self.pending.get(&key) != Some(&request_id) {
            return None;
        }
        self.pending.remove(&key);
        Some(toolbar_request == Some(request_id))
    }
}

fn serial_write_failure(
    binding: &UiSessionBinding,
    error: &dustterm_application::AppError,
) -> gpui_kit::SharedString {
    let id = binding.session_id.as_str();
    let generation = binding.session_generation;
    let detail = crate::locale::static_text(error.public_message());
    crate::locale::text(format!(
        "Serial {id} (generation {generation}) may have been partially written. Check the device state. {detail}"
    ))
}

impl RootView {
    pub(super) fn render_serial_debug_toolbar(
        &mut self,
        binding: &UiSessionBinding,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let stale = self
            .serial_toolbars
            .get(&binding.session_id)
            .is_some_and(|entry| entry.binding != *binding);
        if stale {
            self.serial_toolbars.remove(&binding.session_id);
        }
        if !self.serial_toolbars.contains_key(&binding.session_id) {
            let control = self
                .services
                .serial_debug
                .as_ref()?
                .for_session(&binding.session_id, binding.session_generation)?;
            let snapshot = control.snapshot().ok()?;
            let toolbar = cx.new(|cx| {
                let mut toolbar = SerialDebugToolbar::new(window, cx);
                toolbar.set_snapshot(snapshot.display, snapshot.dtr, snapshot.rts, snapshot.baud_rate, false, cx);
                toolbar
            });
            let callback_binding = binding.clone();
            let subscription =
                cx.subscribe(&toolbar, move |root, _, event: &SerialToolbarEvent, cx| {
                    root.handle_serial_debug_event(&callback_binding, event.clone(), cx);
                });
            self.serial_toolbars.insert(
                binding.session_id.clone(),
                BoundSerialToolbar {
                    binding: binding.clone(),
                    control,
                    toolbar,
                    visible: false,
                    pending: None,
                    _subscription: subscription,
                },
            );
        }
        let entry = self.serial_toolbars.get(&binding.session_id)?;
        let visible = entry.visible;
        let toolbar = entry.toolbar.clone();
        let session_id = binding.session_id.clone();
        let expected_binding = binding.clone();
        let toggle = Button::new(format!("serial-debug-toggle-{}", session_id.as_str()))
            .compact()
            .outline()
            .label(if visible {
                crate::locale::text("Hide serial controls")
            } else {
                crate::locale::text("Serial controls")
            })
            .on_click(cx.listener(move |root, _, _, cx| {
                if let Some(entry) = root
                    .serial_toolbars
                    .get_mut(&session_id)
                    .filter(|entry| entry.binding == expected_binding)
                {
                    entry.visible = !entry.visible;
                    root.refresh_transient_terminal(cx);
                }
            }));
        let theme = ThemeTokens::current(window, cx);
        Some(
            div()
                .w_full()
                .flex()
                .flex_col()
                .px_2()
                .py_1()
                .gap_1()
                .bg(theme.panel)
                .border_b_1()
                .border_color(theme.border)
                .child(div().flex().justify_end().child(toggle))
                .when(visible, |row| row.child(toolbar))
                .into_any_element(),
        )
    }

    fn handle_serial_debug_event(
        &mut self,
        binding: &UiSessionBinding,
        event: SerialToolbarEvent,
        cx: &mut Context<Self>,
    ) {
        if self.terminal_view_bindings.get(&binding.session_id) != Some(binding)
            || self
                .services
                .serial_debug
                .as_ref()
                .and_then(|registry| {
                    registry.for_session(&binding.session_id, binding.session_generation)
                })
                .is_none()
        {
            return;
        }
        let Some(entry) = self
            .serial_toolbars
            .get_mut(&binding.session_id)
            .filter(|entry| entry.binding == *binding && entry.pending.is_none())
        else {
            return;
        };
        let Some(request_id) = self.serial_requests.begin(binding) else {
            return;
        };
        entry.pending = Some(request_id);
        let control = entry.control.clone();
        let toolbar = entry.toolbar.clone();
        if let Ok(snapshot) = control.snapshot() {
            set_toolbar_snapshot(&toolbar, snapshot, true, cx);
        }
        let executor = self.services.executor.clone();
        let binding = binding.clone();
        let new_speed = match &event {
            SerialToolbarEvent::ToggleLineControl(lines) => lines.baud_rate,
            _ => None,
        };
        let device_write = !matches!(event, SerialToolbarEvent::UpdateDisplayOptions(_));
        cx.spawn(async move |root, cx| {
            let result = executor
                .run(move |cancel| async move {
                    if cancel.is_cancelled() {
                        return Err(dustterm_application::AppError::cancelled(
                            "The serial debug action was cancelled",
                        ));
                    }
                    let action = match event {
                        SerialToolbarEvent::UpdateDisplayOptions(options) => {
                            control.update_display(options)
                        }
                        SerialToolbarEvent::SendHex(text) => {
                            control.send_hex(&text).await.map(|_| ())
                        }
                        SerialToolbarEvent::ToggleLineControl(lines) => {
                            control.set_line_control(lines).await.map(|_| ())
                        }
                    };
                    Ok((action, control.snapshot()))
                })
                .await;
            let _ = root.update(cx, |root, cx| {
                let entry = root
                    .serial_toolbars
                    .get_mut(&binding.session_id)
                    .filter(|entry| {
                        entry.binding == binding
                            && root.terminal_view_bindings.get(&binding.session_id)
                                == Some(&binding)
                    });
                let Some(attached) = root.serial_requests.finish(
                    &binding,
                    request_id,
                    entry.as_ref().and_then(|entry| entry.pending),
                ) else {
                    return;
                };
                let mut entry = entry.filter(|_| attached);
                let (action, snapshot) = match result {
                    Ok((action, snapshot)) => (action, Some(snapshot)),
                    Err(error) => (
                        Err(error),
                        entry.as_ref().map(|entry| entry.control.snapshot()),
                    ),
                };
                if let Some(entry) = entry.as_mut() {
                    entry.pending = None;
                    match snapshot {
                        Some(Ok(snapshot)) => {
                            set_toolbar_snapshot(&entry.toolbar, snapshot, false, cx)
                        }
                        Some(Err(error)) => {
                            root.status = Some(crate::locale::static_text(error.public_message()).to_owned().into())
                        }
                        None => {}
                    }
                }
                if action.is_ok()
                    && let Some(speed) = new_speed
                {
                    root.remember_serial_speed(&binding, speed, cx);
                }
                if let Err(error) = action {
                    use dustterm_application::PublicErrorCode;
                    if device_write
                        && !matches!(
                            error.public_code(),
                            PublicErrorCode::Invalid
                                | PublicErrorCode::CapabilityNotSupported
                                | PublicErrorCode::Unsupported
                                | PublicErrorCode::Cancelled
                        )
                    {
                        root.status = Some(serial_write_failure(&binding, &error));
                    } else if attached {
                        root.status = Some(crate::locale::static_text(error.public_message()).to_owned().into());
                    }
                }
                root.refresh_transient_terminal(cx);
            });
        })
        .detach();
    }

    /// A port from the automatic group opens with this speed next time. A saved host keeps the
    /// speed from its own configuration.
    fn remember_serial_speed(
        &mut self,
        binding: &UiSessionBinding,
        speed: u32,
        cx: &mut Context<Self>,
    ) {
        let port = self
            .workspace_runtime
            .panes()
            .filter(|(_, pane)| pane.session_id.as_ref() == Some(&binding.session_id))
            .find_map(|(_, pane)| match pane.persisted.target.as_ref()? {
                WorkspaceTargetRef::Serial { host_id } => serial_port_name(host_id),
                _ => None,
            });
        if let Some(port) = port {
            self.set_serial_port_speed(port, speed, cx);
        }
    }

    /// Chosen in the host list: an open terminal changes at once, others use it next time.
    pub(super) fn choose_serial_port_speed(
        &mut self,
        port: &str,
        speed: u32,
        cx: &mut Context<Self>,
    ) {
        let open = self.workspace_runtime.panes().find_map(|(_, pane)| {
            let WorkspaceTargetRef::Serial { host_id } = pane.persisted.target.as_ref()? else {
                return None;
            };
            let session_id = pane.session_id.as_ref()?;
            (serial_port_name(host_id).as_deref() == Some(port))
                .then(|| self.serial_toolbars.get(session_id))?
                .map(|entry| entry.binding.clone())
        });
        if let Some(binding) = open {
            let event = SerialToolbarEvent::ToggleLineControl(SerialLineControl {
                baud_rate: Some(speed),
                ..SerialLineControl::default()
            });
            self.handle_serial_debug_event(&binding, event, cx);
        }
        self.set_serial_port_speed(port.to_owned(), speed, cx);
    }

    fn set_serial_port_speed(
        &mut self,
        port: String,
        speed: u32,
        cx: &mut Context<Self>,
    ) {
        self.preferences_panel.update(cx, |panel, cx| {
            panel.set_serial_port_speed(port, speed, cx);
        });
    }

    pub(super) fn invalidate_serial_toolbar(&mut self, session_id: &SessionId) {
        self.serial_toolbars.remove(session_id);
    }
}

#[cfg(test)]
#[path = "../../tests/unit/root_serial_toolbar.rs"]
mod tests;

fn set_toolbar_snapshot(
    toolbar: &Entity<SerialDebugToolbar>,
    snapshot: SerialDebugSnapshot,
    pending: bool,
    cx: &mut Context<RootView>,
) {
    toolbar.update(cx, |toolbar, cx| {
        toolbar.set_snapshot(snapshot.display, snapshot.dtr, snapshot.rts, snapshot.baud_rate, pending, cx)
    });
}
