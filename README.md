# Moondash

Moondash is a native Rust and Slint touchscreen interface for Klipper and
[Moonraker](https://github.com/Arksine/moonraker). It runs in a Linux desktop
session or as a Wayland kiosk with Labwc. It supports print monitoring, file
browsing, job queues, printer controls, and the
[AFC Klipper add-on](https://github.com/ArmoredTurtle/AFC-Klipper-Add-On).

## Build and run

Install a current stable Rust toolchain, a C toolchain, pkg-config, and
Fontconfig development headers (`libfontconfig1-dev` on Debian). Then run:

```sh
cargo run --locked -- --app-config /path/to/moondash.cfg
```

For a kiosk, add `--fullscreen`. Moondash uses `./config.cfg` when present and
otherwise looks for `~/printer_data/config/moondash.cfg`. Settings offers the original controls and a configuration-file
editor. Both read existing Moondash configuration files and preserve their
comments and shortcut sections. The native UI honors the configured dark
mode and primary and secondary colors. Custom logos can sit alongside the config file
as `moondash_logo.png`, `.webp`, `.jpg`, or `.gif`.

English and German interface strings live in `src/locales/en.json` and
`src/locales/de.json`. Both Slint and Rust use these catalogs.

### Portrait displays

Moondash switches to portrait layout whenever the window is taller than it is
wide. The dashboard puts notifications at the top and shortcuts immediately
below them. Navigation stays at the bottom. The automatic file grid swaps rows and
columns on rotation. Explicit grid settings stay as configured.

On a Wayland kiosk with output management support, choose **Settings → Settings
→ Display orientation** and select **90°** or **270°** to turn the display.
This rotates all enabled outputs. On a Moondash-managed Labwc kiosk, the same
setting also updates the touchscreen calibration and reloads Labwc. This works
with the stock kiosk configuration from older installs and configurations with
the Moondash touch rotation markers in Labwc's `rc.xml`. For a custom Labwc
configuration that already calibrates touch, update its `calibrationMatrix`
along with the output orientation. If the desktop already handles rotation,
leave Moondash's orientation at **0°**.

### Rendering

Moondash renders with **OpenGL** (Slint's FemtoVG renderer) and falls back to
Slint's software renderer if OpenGL fails. Settings can force the software
renderer. Startup logs report the renderer used. To force a particular renderer
while diagnosing a device, pass `--renderer opengl` or `--renderer software`.

## Logs

Moondash writes to `~/printer_data/logs/moondash.log` under the account running
the app. It rolls the file at local midnight and keeps older logs as
`moondash-YYYY-MM-DD.tar.gz` archives. Moondash sends the same log entries to
the run console. The log includes renderer startup,
Moonraker connections, printer state changes, button and dialog actions, and
before-and-after values for printer controls and app settings. New or changed
notifications include their source, severity, title, and detail; notification
dismissals are recorded as well. It omits free-form input, credentials, and raw
G-code. Console entries use UTC millisecond timestamps, a four-character source
tag and level label, and a gray metadata prefix. Routine info messages use the
default console foreground. Active notification severity appears once in the
prefix; informational notices are cyan and successful notifications green.
Dismissals use a magenta `[DISM]` prefix without repeating the original severity
in the console; the saved log retains it. Warnings are yellow and errors red.
Colors are enabled by default in terminal and IDE consoles; `NO_COLOR` or
`MOONDASH_LOG_COLOR=0` disables them. The active log and archives remain plain
text.

## Webcam hardware decoding

Moondash tries the available hardware decoders for MJPEG previews and uses its
built-in Rust decoder if the helper, driver, or camera format is unsupported.
The startup renderer choice is independent of webcam decoding. Moondash logs the
hardware backend when it delivers its first frame.

| Platform | Optional Linux runtime |
| --- | --- |
| AMD or Intel | FFmpeg with VA-API and a driver exposing baseline JPEG decode |
| NVIDIA | FFmpeg with `mjpeg_cuvid` and an NVIDIA driver and GPU supporting JPEG decode |
| Rockchip, including RK3576 | A vendor kernel with MPP and RGA, and an FFmpeg build with `mjpeg_rkmpp` and `scale_rkrga` |
| Raspberry Pi 4 and other ARM boards | GStreamer with `v4l2jpegdec` exposed by a working V4L2 JPEG decoder |

## Install the Wayland kiosk

```sh
git clone https://github.com/Ludwig-3D/moondash
cd moondash
./scripts/install.sh
```

The installer uses the Moondash APT repository and configures Labwc and the
systemd service. Debian Bookworm and Trixie packages are built for amd64,
arm64, and armhf. To build a local package on Debian:

```sh
cargo build --locked --release
./scripts/package-deb.sh
```

To remove the kiosk service and package:

```sh
sudo systemctl disable --now moondash
sudo rm /etc/systemd/system/moondash.service
sudo systemctl daemon-reload
sudo apt remove moondash
```

## License

Moondash's source code is available under the MIT License. Native release
binaries include Slint under its GPLv3 option and are distributed under GPLv3.
See [Slint's licensing terms](https://slint.dev/terms-and-conditions).
