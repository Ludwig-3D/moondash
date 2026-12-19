#!/bin/bash
set -e

yellow=$(echo -en "\e[93m")
green=$(echo -en "\e[92m")
red=$(echo -en "\e[91m")
default=$(echo -en "\e[39m")

MCCONFIGFILE="/home/$(whoami)/printer_data/config/moondash.cfg"

status_msg(){ echo; echo -e "${yellow}###### $1${default}"; }
ok_msg(){ echo -e "${green}>>>>>> $1${default}"; }
warn_msg(){ echo -e "${red} $1${default}"; }

for ARGUMENT in "$@"; do
  KEY=$(echo "$ARGUMENT" | cut -f1 -d=)
  VALUE=$(echo "$ARGUMENT" | cut -f2- -d=)

  case "$KEY" in
    --config_path|--app_config)
      MCCONFIGFILE="${VALUE}"
      ;;
  esac
done

if [[ ${UID} == '0' ]]; then
  warn_msg "You can't run this script as root!"
  exit 1
fi

status_msg "Installing labwc autostart and config"

labwc_config_dir="${XDG_CONFIG_HOME:-$HOME/.config}/labwc"
mkdir -p "$labwc_config_dir"

cat > "$labwc_config_dir/autostart" <<EOF
#!/bin/sh
swayidle -w \
  timeout 2 'wtype -M alt -M logo -k h -m logo -m alt' &

exec sh -c 'sleep 0.25; wtype -M alt -M logo -k h -m logo -m alt' &

exec /usr/bin/moondash --fullscreen --app-config "$MCCONFIGFILE"
EOF

chmod +x "$labwc_config_dir/autostart"

cat > "$labwc_config_dir/rc.xml" <<'EOF'
<?xml version="1.0"?>
<openbox_config>
	<keyboard>
		<keybind key="A-W-h">
      <action name="HideCursor" />
      <action name="WarpCursor" x="-1" y="-1" />
		</keybind>
	</keyboard>
	<!-- Moondash touch rotation begin -->
	<!-- Moondash touch rotation end -->
</openbox_config>
EOF

ok_msg "labwc config installed"
