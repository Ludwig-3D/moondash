#!/bin/bash
set -e

green=$(echo -en "\e[92m")
yellow=$(echo -en "\e[93m")
red=$(echo -en "\e[91m")
cyan=$(echo -en "\e[96m")
default=$(echo -en "\e[39m")

SCRIPTPATH="$( cd "$(dirname "$0")" >/dev/null 2>&1 ; pwd -P )"

MCSERVICENAME="moondash"
MCCONFIGFILE="/home/$(whoami)/printer_data/config/moondash.cfg"

status_msg(){ echo; echo -e "${yellow}###### $1${default}"; }
ok_msg(){ echo -e "${green}>>>>>> $1${default}"; }
warn_msg(){ echo -e "${red} $1${default}"; }
title_msg(){ echo -e "${cyan}$1${default}"; }

for ARGUMENT in "$@"; do
  KEY=$(echo "$ARGUMENT" | cut -f1 -d=)
  VALUE=$(echo "$ARGUMENT" | cut -f2- -d=)

  case "$KEY" in
    --config_path|--app_config)
      MCCONFIGFILE="${VALUE}"
      ;;
    --service_suffix)
      MCSERVICENAME="${MCSERVICENAME}_${VALUE}"
      ;;
  esac
done

if [[ ${UID} == '0' ]]; then
  warn_msg "You can't run this script as root!"
  exit 1
fi

questions() {
  title_msg "Welcome to the Moondash kiosk installer."

  status_msg "Please enter your Moondash config file"
  read -p "$cyan Config file (leave empty for $MCCONFIGFILE): $default" config_file

  if [[ "$config_file" != "" ]]; then
    MCCONFIGFILE="$config_file"
  fi

  ok_msg "Moondash config file set: $MCCONFIGFILE"
}

setup_custom_apt_repo() {
  status_msg "Enable tludwig dev repo"
  curl -fsSL https://apt.tludwig.dev/install.sh | sh
}

install_packages() {
  status_msg "Update package data"
  sudo apt update

  status_msg "Install kiosk dependencies"
  sudo apt-get -y install --no-install-recommends \
    labwc \
    dbus-user-session \
    fonts-dejavu-core \
    libgl1-mesa-dri \
    libegl1 \
    libegl-mesa0 \
    libgles2 \
    swayidle wtype \
    moondash seatd

  status_msg "Emable seatd service"
  sudo systemctl enable --now seatd
}

modify_user() {
  status_msg "Update user permissions"
  sudo usermod -aG video,render,input,tty "$USER"
  sudo loginctl enable-linger "$USER"
}

install_service() {
  "$SCRIPTPATH/generateService.sh" --app_config="$MCCONFIGFILE" --service_suffix="${MCSERVICENAME#moondash_}"
}

install_polkit_rules() {
  "$SCRIPTPATH/installPolkitRules.sh" --service_suffix="${MCSERVICENAME#moondash_}"
}

install_labwc_config() {
  if [[ -x "$SCRIPTPATH/installLabwcConfig.sh" ]]; then
    "$SCRIPTPATH/installLabwcConfig.sh" --app_config="$MCCONFIGFILE"
  else
    warn_msg "installLabwcConfig.sh not found or not executable."
    exit 1
  fi
}

questions
setup_custom_apt_repo
install_packages
modify_user
install_labwc_config
install_polkit_rules
install_service

ok_msg "Installation finished. Reboot is recommended."