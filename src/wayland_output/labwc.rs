use std::{
    env, fs,
    io::{self, Write},
    path::{Path, PathBuf},
    process::Command,
};

use wayland_client::protocol::wl_output::Transform;

const BEGIN: &str = "<!-- Moondash touch rotation begin -->";
const END: &str = "<!-- Moondash touch rotation end -->";

// Recognize the unmodified rc.xml installed by earlier versions. Custom
// configurations must opt in with the markers.
const LEGACY_CONFIG: &str = concat!(
    "<?xml version=\"1.0\"?>\n",
    "<openbox_config>\n",
    "\t<keyboard>\n",
    "\t\t<keybind key=\"A-W-h\">\n",
    "      <action name=\"HideCursor\" />\n",
    "      <action name=\"WarpCursor\" x=\"-1\" y=\"-1\" />\n",
    "\t\t</keybind>\n",
    "\t</keyboard>\n",
    "</openbox_config>\n",
);

fn config_path() -> Option<PathBuf> {
    env::var("LABWC_PID")
        .ok()?
        .parse::<u32>()
        .ok()
        .filter(|pid| *pid > 1)?;
    let dir = env::var_os("XDG_CONFIG_HOME")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))?;
    Some(dir.join("labwc/rc.xml"))
}

fn calibration_matrix(transform: Transform) -> &'static str {
    // Match wlroots' output transform from physical coordinates to layout
    // coordinates. Libinput uses normalized coordinates with y pointing down.
    match transform {
        Transform::_90 => "0 -1 1 1 0 0",
        Transform::_180 => "-1 0 1 0 -1 1",
        Transform::_270 => "0 1 0 -1 0 1",
        _ => "1 0 0 0 1 0",
    }
}

fn updated_config(config: &str, transform: Transform) -> Option<String> {
    let matrix = calibration_matrix(transform);
    let managed = format!(
        "{BEGIN}\n\t<libinput>\n\t\t<device category=\"touch\">\n\
         \t\t\t<calibrationMatrix>{matrix}</calibrationMatrix>\n\
         \t\t</device>\n\t</libinput>\n\t{END}"
    );
    if config == LEGACY_CONFIG {
        let prefix = config.strip_suffix("</openbox_config>\n")?;
        return Some(format!("{prefix}\t{managed}\n</openbox_config>\n"));
    }
    let (prefix, rest) = config.split_once(BEGIN)?;
    let (_, suffix) = rest.split_once(END)?;
    Some(format!("{prefix}{managed}{suffix}"))
}

fn replace_config(path: &Path, config: &str) -> io::Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(path.parent().expect("rc.xml has a parent"))?;
    file.as_file()
        .set_permissions(fs::metadata(path)?.permissions())?;
    file.write_all(config.as_bytes())?;
    file.persist(path)?;
    Ok(())
}

fn reload() -> Result<(), String> {
    let status = Command::new("labwc")
        .arg("--reconfigure")
        .status()
        .map_err(|error| format!("failed to reload Labwc touch calibration: {error}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!(
            "Labwc touch calibration reload exited with {status}"
        ))
    }
}

pub(super) fn with_touch_rotation(
    transform: Transform,
    rotate_display: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    let Some(path) = config_path() else {
        return rotate_display();
    };
    let path = match path.canonicalize() {
        Ok(path) => path,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return rotate_display(),
        Err(error) => return Err(format!("failed to locate Labwc configuration: {error}")),
    };
    let original = fs::read_to_string(&path)
        .map_err(|error| format!("failed to read {}: {error}", path.display()))?;
    let Some(updated) = updated_config(&original, transform).filter(|value| *value != original)
    else {
        return rotate_display();
    };
    replace_config(&path, &updated)
        .map_err(|error| format!("failed to write Labwc touch calibration: {error}"))?;

    if let Err(error) = reload().and_then(|()| rotate_display()) {
        // Keep touch aligned to the previous output orientation if the request fails.
        // Labwc needs an explicit identity matrix to reset a running device
        // when the original file had no managed calibration.
        let had_matrix = original
            .split_once(BEGIN)
            .and_then(|(_, rest)| rest.split_once(END))
            .is_some_and(|(section, _)| section.contains("<calibrationMatrix>"));
        let rollback = if had_matrix {
            original
        } else {
            updated_config(&original, Transform::Normal).unwrap_or(original)
        };
        let restored = replace_config(&path, &rollback)
            .map_err(|error| error.to_string())
            .and_then(|()| reload());
        return Err(match restored {
            Ok(()) => error,
            Err(restore_error) => {
                format!("{error}. Could not restore Labwc touch calibration: {restore_error}")
            }
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn managed_touch_calibration_updates_and_migrates_the_original_kiosk_config() {
        let mut config = LEGACY_CONFIG.to_owned();
        for (transform, matrix) in [
            (Transform::_90, "0 -1 1 1 0 0"),
            (Transform::_270, "0 1 0 -1 0 1"),
            (Transform::_180, "-1 0 1 0 -1 1"),
            (Transform::Normal, "1 0 0 0 1 0"),
        ] {
            config = updated_config(&config, transform).unwrap();
            assert!(config.contains(&format!("<calibrationMatrix>{matrix}</calibrationMatrix>")));
            assert!(config.contains("<action name=\"HideCursor\" />"));
            assert_eq!(config.matches("<calibrationMatrix>").count(), 1);
            assert_eq!(config.matches(BEGIN).count(), 1);
        }

        let custom = LEGACY_CONFIG.replace("A-W-h", "C-h");
        assert!(updated_config(&custom, Transform::_90).is_none());
    }
}
