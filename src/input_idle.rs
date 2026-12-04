use evdev::{Device, EventType, KeyCode};
use std::{fs, path::Path};

pub fn has_physical_keyboard() -> bool {
    let Ok(devices) = fs::read_dir("/sys/class/input") else {
        return false;
    };
    devices
        .flatten()
        .filter(|entry| is_event_device(&entry.path()))
        .any(|entry| {
            let path = entry.path();
            // uinput keyboards emulate hardware for the compositor but cannot replace touch input.
            if fs::canonicalize(&path)
                .is_ok_and(|path| path.starts_with("/sys/devices/virtual/input"))
            {
                return false;
            }
            if let Ok(number) = fs::read_to_string(path.join("dev"))
                && let Ok(properties) = fs::read_to_string(
                    Path::new("/run/udev/data").join(format!("c{}", number.trim())),
                )
                && properties
                    .lines()
                    .any(|line| line == "E:ID_INPUT_KEYBOARD=1")
            {
                return true;
            }
            Device::open(Path::new("/dev/input").join(entry.file_name())).is_ok_and(|device| {
                device.supported_keys().is_some_and(|keys| {
                    [
                        KeyCode::KEY_A,
                        KeyCode::KEY_Z,
                        KeyCode::KEY_SPACE,
                        KeyCode::KEY_ENTER,
                    ]
                    .into_iter()
                    .all(|key| keys.contains(key))
                })
            })
        })
}

pub fn open_input_devices() -> Result<Vec<Device>, String> {
    let mut devices = Vec::new();

    let entries = fs::read_dir("/dev/input")
        .map_err(|e| format!("[idle watcher] failed to read /dev/input: {e}"))?;

    for entry in entries.flatten() {
        let path = entry.path();

        if !is_event_device(&path) {
            continue;
        }

        if let Ok(device) = Device::open(path)
            && should_watch_device(&device)
            && device.set_nonblocking(true).is_ok()
        {
            devices.push(device);
        }
    }

    if devices.is_empty() {
        return Err("[idle watcher] no readable /dev/input/event* devices found".to_string());
    }

    Ok(devices)
}

fn should_watch_device(device: &Device) -> bool {
    device
        .supported_keys()
        .is_some_and(|keys| keys.iter().next().is_some())
        || device
            .supported_absolute_axes()
            .is_some_and(|axes| axes.iter().next().is_some())
        || device
            .supported_relative_axes()
            .is_some_and(|axes| axes.iter().next().is_some())
}

fn is_event_device(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .map(|name| name.starts_with("event"))
        .unwrap_or(false)
}

pub fn is_real_input_event(event_type: EventType) -> bool {
    matches!(
        event_type,
        EventType::KEY | EventType::RELATIVE | EventType::ABSOLUTE | EventType::SWITCH
    )
}
