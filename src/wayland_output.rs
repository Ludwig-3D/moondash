//! Applies Wayland output rotation and updates calibration on managed Labwc kiosks.

mod labwc;

use wayland_client::{
    Connection, Dispatch, QueueHandle, WEnum, event_created_child,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{wl_output::Transform, wl_registry},
};
use wayland_protocols_wlr::output_management::v1::client::{
    zwlr_output_configuration_head_v1::ZwlrOutputConfigurationHeadV1,
    zwlr_output_configuration_v1::{self, ZwlrOutputConfigurationV1},
    zwlr_output_head_v1::{self, ZwlrOutputHeadV1},
    zwlr_output_manager_v1::{self, ZwlrOutputManagerV1},
    zwlr_output_mode_v1::ZwlrOutputModeV1,
};

/// The orientations offered in the settings, in degrees clockwise.
pub const ROTATIONS: [u16; 4] = [0, 90, 180, 270];

/// Reads a saved rotation, falling back to upright for anything unknown.
pub fn rotation_setting(value: &serde_json::Value) -> u16 {
    value
        .as_u64()
        .or_else(|| value.as_str().and_then(|text| text.trim().parse().ok()))
        .and_then(|degrees| u16::try_from(degrees).ok())
        .filter(|degrees| ROTATIONS.contains(degrees))
        .unwrap_or(0)
}

fn transform(degrees: u16) -> Transform {
    match degrees {
        90 => Transform::_90,
        180 => Transform::_180,
        270 => Transform::_270,
        _ => Transform::Normal,
    }
}

struct Head {
    proxy: ZwlrOutputHeadV1,
    name: String,
    enabled: bool,
    transform: Option<Transform>,
}

#[derive(Default)]
struct State {
    heads: Vec<Head>,
    serial: Option<u32>,
    result: Option<Result<(), String>>,
}

impl State {
    fn head(&mut self, proxy: &ZwlrOutputHeadV1) -> Option<&mut Head> {
        self.heads.iter_mut().find(|head| head.proxy == *proxy)
    }
}

/// Rotates every enabled output to `degrees` clockwise. Outputs that are already
/// turned that way are left alone, and nothing is sent if all of them are.
pub fn set_rotation(degrees: u16) -> Result<(), String> {
    let wanted = transform(degrees);
    labwc::with_touch_rotation(wanted, || set_output_transform(wanted, degrees))
}

fn set_output_transform(wanted: Transform, degrees: u16) -> Result<(), String> {
    let conn = Connection::connect_to_env()
        .map_err(|error| format!("failed to connect to Wayland: {error}"))?;
    let (globals, mut queue) = registry_queue_init::<State>(&conn)
        .map_err(|error| format!("failed to init Wayland registry: {error}"))?;
    let qh = queue.handle();
    let manager = globals
        .bind::<ZwlrOutputManagerV1, _, _>(&qh, 1..=4, ())
        .map_err(|_| "compositor does not expose zwlr_output_manager_v1".to_string())?;

    let mut state = State::default();
    while state.serial.is_none() {
        queue
            .blocking_dispatch(&mut state)
            .map_err(|error| format!("Wayland output query failed: {error}"))?;
    }
    let serial = state.serial.expect("loop waits for the serial");

    let enabled: Vec<_> = state.heads.iter().filter(|head| head.enabled).collect();
    if enabled.is_empty() {
        return Err("no enabled outputs to rotate".into());
    }
    if enabled.iter().all(|head| head.transform == Some(wanted)) {
        log::info!(target: "moondash::display", "outputs already rotated to {degrees}°");
        return Ok(());
    }

    let configuration = manager.create_configuration(serial, &qh, ());
    for head in &state.heads {
        if head.enabled {
            let configured = configuration.enable_head(&head.proxy, &qh, ());
            configured.set_transform(wanted);
            log::info!(target: "moondash::display", "rotating {} to {degrees}°", head.name);
        } else {
            configuration.disable_head(&head.proxy);
        }
    }
    configuration.apply();
    while state.result.is_none() {
        queue
            .blocking_dispatch(&mut state)
            .map_err(|error| format!("Wayland output configuration failed: {error}"))?;
    }
    configuration.destroy();
    manager.stop();
    let _ = conn.flush();
    state.result.expect("loop waits for the result")
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZwlrOutputManagerV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &ZwlrOutputManagerV1,
        event: zwlr_output_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_output_manager_v1::Event::Head { head } => state.heads.push(Head {
                proxy: head,
                name: String::new(),
                enabled: false,
                transform: None,
            }),
            zwlr_output_manager_v1::Event::Done { serial } => state.serial = Some(serial),
            _ => {}
        }
    }

    event_created_child!(State, ZwlrOutputManagerV1, [
        zwlr_output_manager_v1::EVT_HEAD_OPCODE => (ZwlrOutputHeadV1, ()),
    ]);
}

impl Dispatch<ZwlrOutputHeadV1, ()> for State {
    fn event(
        state: &mut Self,
        proxy: &ZwlrOutputHeadV1,
        event: zwlr_output_head_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwlr_output_head_v1::Event::Finished = event {
            state.heads.retain(|head| head.proxy != *proxy);
            return;
        }
        let Some(head) = state.head(proxy) else {
            return;
        };
        match event {
            zwlr_output_head_v1::Event::Name { name } => head.name = name,
            zwlr_output_head_v1::Event::Enabled { enabled } => head.enabled = enabled != 0,
            zwlr_output_head_v1::Event::Transform {
                transform: WEnum::Value(transform),
            } => head.transform = Some(transform),
            _ => {}
        }
    }

    event_created_child!(State, ZwlrOutputHeadV1, [
        zwlr_output_head_v1::EVT_MODE_OPCODE => (ZwlrOutputModeV1, ()),
    ]);
}

impl Dispatch<ZwlrOutputConfigurationV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &ZwlrOutputConfigurationV1,
        event: zwlr_output_configuration_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        state.result = Some(match event {
            zwlr_output_configuration_v1::Event::Succeeded => Ok(()),
            zwlr_output_configuration_v1::Event::Failed => {
                Err("compositor rejected the output rotation".into())
            }
            zwlr_output_configuration_v1::Event::Cancelled => {
                Err("output configuration changed meanwhile, try again".into())
            }
            _ => return,
        });
    }
}

wayland_client::delegate_noop!(State: ignore ZwlrOutputModeV1);
wayland_client::delegate_noop!(State: ignore ZwlrOutputConfigurationHeadV1);

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn rotation_setting_accepts_quarter_turns_only() {
        for (value, expected) in [
            (json!(90), 90),
            (json!("270"), 270),
            (json!(" 180 "), 180),
            (json!(45), 0),
            (json!("sideways"), 0),
            (json!(null), 0),
        ] {
            assert_eq!(rotation_setting(&value), expected, "{value}");
        }
    }
}
