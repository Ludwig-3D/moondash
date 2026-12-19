use std::borrow::Cow;

pub(super) fn screen(page: &str, tab: &str) -> &'static str {
    match (page, tab) {
        ("home", _) => "Dashboard",
        ("files", _) => "Print List",
        ("tune", "print") => "Print Options",
        ("tune", "afc") => "Filament",
        ("tune", "objects") => "Print Objects",
        ("tune", "queue") => "Job Queue",
        ("tune", _) => "Controls",
        ("settings", "network") => "Network",
        ("settings", "config") => "Settings",
        ("settings", "tools") => "Tools",
        ("settings", "host") => "Resources",
        ("settings", "shortcuts") => "Shortcuts",
        ("settings", "updates") => "Updates",
        ("settings", _) => "Settings",
        ("debug", _) => "Diagnostics",
        _ => "Unknown screen",
    }
}

fn recorded_by_state(action: &str) -> bool {
    matches!(
        action,
        "show-afc" | "show-objects" | "show-queue" | "show-updates" | "dismiss-notification"
    )
}

pub(super) fn pressed(action: &str, argument: &str, page: &str, tab: &str) {
    if recorded_by_state(action) {
        return;
    }
    let description = match action {
        "file" => "Opened print file details",
        "folder" if argument.is_empty() => "Opened the root print folder",
        "folder" => "Opened a print folder",
        "up" => "Went up one print folder",
        "file-context" => "Opened print file or folder actions",
        "file-page-next" => "Opened the next page of print files",
        "file-page-previous" => "Opened the previous page of print files",
        "file-filter" => "Opened the print file filter",
        "file-filter-done" => "Finished editing the print file filter",
        "file-sort" => "Changed the print file sort order",
        "print-file" => "Requested to start a print",
        "queue-file" => "Requested to add a print to the queue",
        "move-selected" => "Opened the move and rename dialog",
        "delete-selected" => "Opened the delete confirmation",
        "apply-delete" => "Confirmed deletion",
        "apply-move" => "Requested to move or rename the selection",
        "tool-mesh" => "Opened Bed Mesh",
        "mesh-open-3d" => "Opened the 3D bed mesh",
        "mesh-close-3d" => "Closed the 3D bed mesh",
        "tool-pid" => "Opened PID Tuning",
        "pid-digit" | "pid-heater" | "pid-run" => return,
        "tool-camera" => "Opened Webcam",
        "tools-home" => "Returned to the tools list",
        "heater" | "temperature-fan" => "Opened temperature controls",
        "speed" => "Opened print speed controls",
        "fan" => "Opened fan controls",
        "toggle-filament-sensor" => "Requested to toggle the filament sensor",
        "pause" => "Requested to pause the print",
        "resume" => "Requested to resume the print",
        "cancel" => "Opened the print cancellation confirmation",
        "power" => "Opened Power Options",
        "power-back" => "Returned to Power Options",
        "power-confirm" => "Confirmed the selected power action",
        "update" => "Requested to install an update",
        "update-all" => "Requested to install all updates",
        "update-refresh" => "Checked for updates",
        "update-info" => "Opened update details",
        "update-close" => "Closed the update dialog",
        "wifi-scan" => "Scanned for Wi-Fi networks",
        "wifi-submit" => "Submitted the Wi-Fi connection form",
        "add-shortcut" => "Opened the new shortcut editor",
        "edit-shortcut" => "Opened the shortcut editor",
        "shortcut-save" => "Requested to save the shortcut",
        _ => {
            log::info!(target: "moondash::ui", "Pressed {} ({})", action.replace('-', " "), screen(page, tab));
            return;
        }
    };
    let location = screen(page, tab);
    if matches!(
        action,
        "heater" | "temperature-fan" | "fan" | "toggle-filament-sensor"
    ) && crate::tools::public_device(argument)
    {
        log::info!(target: "moondash::ui", "{description} for {argument} ({location})");
    } else {
        log::info!(target: "moondash::ui", "{description} ({location})");
    }
}

#[cfg(test)]
mod tests {
    use super::recorded_by_state;

    #[test]
    fn notification_dismissals_skip_the_generic_activity_entry() {
        assert!(recorded_by_state("dismiss-notification"));
        assert!(!recorded_by_state("open-dashboard"));
    }
}

fn dialog_name(mode: &str, action: &str) -> Cow<'static, str> {
    match (mode, action) {
        ("power", _) => "Power Options".into(),
        ("temperature", _) => "Temperature".into(),
        ("speed", _) => "Print Speed".into(),
        ("fan", _) => "Fan".into(),
        ("print", _) => "Print Details".into(),
        ("file-context", _) => "File Actions".into(),
        ("confirm", "cancel") => "Cancel Print".into(),
        ("confirm", "update") => "Install Update".into(),
        ("confirm", "update-all") => "Install All Updates".into(),
        (_, _) if !action.is_empty() => action.replace('-', " ").into(),
        (_, "") if !mode.is_empty() => mode.replace('-', " ").into(),
        _ => "dialog".into(),
    }
}

pub(super) fn submitted(mode: &str, action: &str, argument: &str) {
    let name = dialog_name(mode, action);
    if matches!(mode, "temperature" | "fan") && crate::tools::public_device(argument) {
        log::info!(target: "moondash::ui", "Submitted {name} for {argument}");
    } else {
        log::info!(target: "moondash::ui", "Submitted {name}");
    }
}

pub(super) fn closed(mode: &str) {
    log::info!(target: "moondash::ui", "Closed {}", dialog_name(mode, ""));
}

pub(super) fn setting_name(path: &str) -> &str {
    match path {
        "styling.darkmode" => "Dark mode",
        "styling.advanced_states" => "Advanced states",
        "styling.animations" => "Animations",
        "styling.primary" => "Primary theme color",
        "styling.secondary" => "Secondary theme color",
        "system.language" => "Language",
        "styling.zoom" => "Display scale",
        "styling.font_scale" => "Font size",
        "dev.force_touch_keyboard" => "Always show touch keyboard",
        "system.use_idle_timeout" => "Display idle timeout",
        "system.idle_timeout" => "Idle timeout duration",
        "system.lock_mode" => "Lock screen",
        "system.lock_pin" => "Lock screen PIN",
        "system.renderer" => "Renderer",
        "system.rotation" => "Display orientation",
        "motion.invert_x" => "Invert X axis",
        "motion.invert_y" => "Invert Y axis",
        "motion.invert_z" => "Invert Z axis",
        "websocket.ip" => "Moonraker address",
        _ => "Setting",
    }
}

pub(super) fn setting_value(path: &str, config: &serde_json::Value) -> Option<String> {
    let (section, key) = path.split_once('.')?;
    let value = &config[section][key];
    let toggle = |default| value.as_bool().unwrap_or(default).to_string();
    Some(match path {
        "styling.darkmode" | "styling.animations" | "system.use_idle_timeout" => toggle(true),
        "styling.advanced_states"
        | "dev.force_touch_keyboard"
        | "motion.invert_x"
        | "motion.invert_y"
        | "motion.invert_z" => toggle(false),
        "system.idle_timeout" => format!("{} s", value.as_u64().unwrap_or(900)),
        "system.rotation" => format!("{}°", crate::wayland_output::rotation_setting(value)),
        "system.language" => match value.as_str() {
            Some("en") => "English".into(),
            Some("de") => "German".into(),
            _ => "System default".into(),
        },
        "system.lock_mode" => value.as_str().unwrap_or("swipe").into(),
        // Never write the PIN itself to the activity log.
        "system.lock_pin" => if value.is_null() || value == "" {
            "not set"
        } else {
            "set"
        }
        .into(),
        "system.renderer" => crate::renderer::Renderer::from_setting(config)
            .setting_name()
            .into(),
        "styling.zoom" => format!("{}%", crate::config::display_scale(config)),
        "styling.font_scale" => format!("{}%", crate::config::font_scale(config)),
        "styling.primary" | "styling.secondary" => {
            let defaults = crate::theme::theme_defaults(
                config["styling"]["darkmode"].as_bool().unwrap_or(true),
            );
            let rgb = value
                .as_str()
                .and_then(crate::theme::parse_rgb)
                .unwrap_or(defaults[usize::from(key == "secondary")]);
            format!("#{rgb:06X}")
        }
        _ => return None,
    })
}
