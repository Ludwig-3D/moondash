#!/bin/bash
set -e

green=$(echo -en "\e[92m")
yellow=$(echo -en "\e[93m")
red=$(echo -en "\e[91m")
default=$(echo -en "\e[39m")

MCSERVICENAME="moondash"

status_msg(){ echo; echo -e "${yellow}###### $1${default}"; }
ok_msg(){ echo -e "${green}>>>>>> $1${default}"; }
warn_msg(){ echo -e "${red} $1${default}"; }

for ARGUMENT in "$@"; do
  KEY=$(echo "$ARGUMENT" | cut -f1 -d=)
  VALUE=$(echo "$ARGUMENT" | cut -f2- -d=)

  case "$KEY" in
    --service_suffix)
      if [[ "$VALUE" != "" && "$VALUE" != "moondash" ]]; then
        MCSERVICENAME="${MCSERVICENAME}_${VALUE}"
      fi
      ;;
  esac
done

if [[ ${UID} == '0' ]]; then
  warn_msg "You can't run this script as root!"
  exit 1
fi

# Moondash shuts down and reboots the host through systemd-logind itself, so it works
# without Moonraker. It runs as a system service outside a login session, where polkit
# would ask for a password; this rule allows it for the kiosk user.
install_polkit_rules() {
  status_msg "Installing polkit rule for shutdown and reboot"

  if ! command -v pkaction > /dev/null 2>&1; then
    warn_msg "polkit is not installed; shutdown and reboot from Moondash won't work"
    return
  fi

  local version
  version=$(pkaction --version 2>/dev/null | grep -oE '[0-9]+(\.[0-9]+)?' | head -n1)
  local actions="org.freedesktop.login1.power-off;org.freedesktop.login1.power-off-multiple-sessions;org.freedesktop.login1.power-off-ignore-inhibit;org.freedesktop.login1.reboot;org.freedesktop.login1.reboot-multiple-sessions;org.freedesktop.login1.reboot-ignore-inhibit"

  # JavaScript rules need polkit 0.106 or newer; older versions only read .pkla files.
  if [[ -n "$version" ]] && awk "BEGIN { exit !($version >= 0.106) }"; then
    local rules="/etc/polkit-1/rules.d/10-$MCSERVICENAME.rules"
    local ids
    ids=$(sed 's/;/",\n        "/g' <<< "$actions")
    sudo tee "$rules" > /dev/null <<RULES
// Installed by Moondash: lets the kiosk user ($USER) shut down and reboot the host.
polkit.addRule(function(action, subject) {
    var allowed = [
        "$ids"
    ];
    if (subject.user == "$USER" && allowed.indexOf(action.id) >= 0) {
        return polkit.Result.YES;
    }
});
RULES
    ok_msg "Installed $rules"
  else
    local pkla="/etc/polkit-1/localauthority/50-local.d/$MCSERVICENAME.pkla"
    sudo mkdir -p "$(dirname "$pkla")"
    sudo tee "$pkla" > /dev/null <<PKLA
[Moondash shutdown and reboot]
Identity=unix-user:$USER
Action=$actions
ResultAny=yes
ResultInactive=yes
ResultActive=yes
PKLA
    ok_msg "Installed $pkla"
  fi
}

install_polkit_rules
