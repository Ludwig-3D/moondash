//! Shut down or reboot the host through systemd-logind, without Moonraker.
//!
//! Moondash runs as a system service outside a logind session, so polkit only
//! allows this with the rule `scripts/installPolkitRules.sh` installs.

/// `action` is "shutdown" or "reboot".
pub async fn request(action: &str) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    {
        let method = match action {
            "shutdown" => "PowerOff",
            "reboot" => "Reboot",
            _ => return Err(format!("unknown power action {action}")),
        };
        let connection = zbus::Connection::system()
            .await
            .map_err(|error| format!("system bus unavailable: {error}"))?;
        // `false`: don't ask interactively; polkit decides from its rules.
        connection
            .call_method(
                Some("org.freedesktop.login1"),
                "/org/freedesktop/login1",
                Some("org.freedesktop.login1.Manager"),
                method,
                &(false,),
            )
            .await
            .map(|_| ())
            .map_err(|error| {
                use zbus::DBusError;
                let (name, message) = match &error {
                    zbus::Error::FDO(e) => (e.name(), e.description()),
                    zbus::Error::MethodError(name, message, _) => (name.as_ref(), message.as_deref()),
                    _ => return error.to_string(),
                };
                if name.as_str().ends_with("InteractiveAuthorizationRequired")
                    || name.as_str().ends_with("AccessDenied")
                {
                    format!(
                        "Not allowed to {action} ({}). Install the polkit rule with scripts/installPolkitRules.sh.",
                        message.unwrap_or_default()
                    )
                } else {
                    error.to_string()
                }
            })
    }

    #[cfg(not(target_os = "linux"))]
    {
        Err(format!("{action} is only supported on Linux"))
    }
}
