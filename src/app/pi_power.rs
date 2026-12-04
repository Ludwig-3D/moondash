use super::Background;
use std::{fs, path::Path, sync::mpsc::Sender, time::Duration};

pub(super) async fn watch(updates: Sender<Background>) {
    let hwmon = Path::new("/sys/class/hwmon");
    let mut alarm = hwmon_alarm(hwmon);
    if alarm.is_none() && !is_raspberry_pi() {
        return;
    }

    let mut previous = false;
    loop {
        let current = match alarm {
            Some(active) => Some(active),
            None => firmware_alarm().await,
        };
        if let Some(active) = current
            && active != previous
        {
            if updates.send(Background::PiUndervoltage(active)).is_err() {
                return;
            }
            previous = active;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
        alarm = hwmon_alarm(hwmon);
    }
}

fn is_raspberry_pi() -> bool {
    [
        "/sys/firmware/devicetree/base/model",
        "/proc/device-tree/model",
    ]
    .into_iter()
    .any(|path| fs::read_to_string(path).is_ok_and(|model| model.starts_with("Raspberry Pi")))
}

fn hwmon_alarm(root: &Path) -> Option<bool> {
    fs::read_dir(root).ok()?.flatten().find_map(|device| {
        let path = device.path();
        if fs::read_to_string(path.join("name")).ok()?.trim() != "rpi_volt" {
            return None;
        }
        // The driver reports undervoltage since its last firmware poll.
        match fs::read_to_string(path.join("in0_lcrit_alarm"))
            .ok()?
            .trim()
        {
            "1" => Some(true),
            "0" => Some(false),
            _ => None,
        }
    })
}

async fn firmware_alarm() -> Option<bool> {
    let mut command = tokio::process::Command::new("vcgencmd");
    command.arg("get_throttled").kill_on_drop(true);
    let output = tokio::time::timeout(Duration::from_secs(1), command.output())
        .await
        .ok()?
        .ok()?;
    if !output.status.success() {
        return None;
    }
    firmware_undervoltage(std::str::from_utf8(&output.stdout).ok()?)
}

fn firmware_undervoltage(output: &str) -> Option<bool> {
    let flags = u32::from_str_radix(output.trim().strip_prefix("throttled=0x")?, 16).ok()?;
    // Bit 0 reports active undervoltage. Bit 16 records historical undervoltage.
    Some(flags & 1 != 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn firmware_warning_uses_only_the_active_undervoltage_bit() {
        assert_eq!(firmware_undervoltage("throttled=0x50005\n"), Some(true));
        assert_eq!(firmware_undervoltage("throttled=0x50004"), Some(false));
        assert_eq!(firmware_undervoltage("throttled=0x80008"), Some(false));
        assert_eq!(firmware_undervoltage("throttled=0x0"), Some(false));
        assert_eq!(firmware_undervoltage("throttled=unknown"), None);
    }

    #[test]
    fn hwmon_warning_only_reads_the_raspberry_pi_voltage_sensor() {
        let root = tempfile::tempdir().unwrap();
        let other = root.path().join("hwmon0");
        fs::create_dir(&other).unwrap();
        fs::write(other.join("name"), "other\n").unwrap();
        fs::write(other.join("in0_lcrit_alarm"), "1\n").unwrap();
        assert_eq!(hwmon_alarm(root.path()), None);

        let pi = root.path().join("hwmon2");
        fs::create_dir(&pi).unwrap();
        fs::write(pi.join("name"), "rpi_volt\n").unwrap();
        fs::write(pi.join("in0_lcrit_alarm"), "1\n").unwrap();
        assert_eq!(hwmon_alarm(root.path()), Some(true));
        fs::write(pi.join("in0_lcrit_alarm"), "0\n").unwrap();
        assert_eq!(hwmon_alarm(root.path()), Some(false));
    }
}
