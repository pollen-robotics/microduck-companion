# Microduck companion

<img src="assets/duck-head-full.png" width="140" align="right">

A microduck head in your menu bar (macOS) or system tray (Linux). It shows what your robot reports
about itself and puts the common `duckctl` commands one click away. Hover over it and the duck opens
its mouth.

## Install

You need two things first:

- **duckctl** — `uv tool install duckctl`, or `brew install pierre-rouanet/tools/duckctl`, or
  [any other way](https://github.com/pollen-robotics/microduck/blob/main/docs/robot/duckctl.md#getting-it).
  Check it works with `duckctl scan`.
- **Rust** — `curl https://sh.rustup.rs -sSf | sh`

### macOS

```sh
git clone git@github.com:pollen-robotics/microduck-companion.git
cd microduck-companion
./scripts/bundle-macos.sh
cp -r target/Microduck.app /Applications/
open /Applications/Microduck.app
```

The first time it talks to the robot, macOS asks for Bluetooth permission. Say yes.

To start it at login, add **Microduck** under System Settings → General → Login Items.

To update it, run `git pull`, then `./scripts/bundle-macos.sh` again. Quit the running copy from its
menu, copy the new app over the old one, and open it.

### Linux

```sh
# Debian/Ubuntu build dependencies. Other distros have the same packages under similar names.
sudo apt install libgtk-3-dev libayatana-appindicator3-dev libxdo-dev zenity libnotify-bin

git clone git@github.com:pollen-robotics/microduck-companion.git
cd microduck-companion
cargo install --path .
duck-companion &
```

On GNOME, tray icons need the
[AppIndicator extension](https://extensions.gnome.org/extension/615/appindicator-support/). To open
Terminal windows, the app tries `$TERMINAL` first, then the usual terminal emulators. Hovering does
not open the mouth on Linux, because the tray there does not report it.

### First run

The app scans for robots. If exactly one is in range, the app picks it. Otherwise, choose one under
**Robot → Scan for robots**. If your robot has its own pairing PIN (`robotctl system pin` on the
robot shows it), set it under **Robot → Set PIN…**.

## What it shows

- Battery percentage and voltage, also shown next to the icon (you can turn that off)
- Whether the control loop is healthy, how fast it runs, CPU temperature, and the hottest motor
- Release, uptime, and Wi-Fi (SSID, IPv4, signal)
- The icon turns grey when the robot does not answer. It gets a red dot when the robot is
  unhealthy or the battery is below 20%, and you get one notification each time that happens.
- The mouth is open while the app is talking to the robot.

## What it does

- Quack
- Stand up (`robot.init`)
- Run a skill. The robot must be driving: press Start on the pad first.
- Open the web console in a browser
- SSH in a Terminal
- Open a Terminal with `DUCK_ROBOT` and `DUCK_PIN` already exported
- **Run duckctl command…**: type any `duckctl` command and it runs in a Terminal
- Read a daemon's logs
- Check for and install updates
- Rename, reboot motors, or reboot the robot

Anything that restarts the robot or turns its torque off asks you to confirm first.

## Light on the robot

Each `duckctl` command is one Bluetooth connection: a scan, a connection, the PIN, the call, and a
disconnect. That takes about 5 s, almost all of it the scan. The robot serves one Bluetooth
connection at a time, so the app keeps its own connections few:

- Only one command runs at a time, through a single queue.
- In the background, the app reads `health` once every 5 minutes. You can change that to 2, 15 or
  30 minutes, or turn it off, under **Background check**. A check is skipped while other work is
  queued.
- Name, release, Wi-Fi and the skill list are read when the app starts and when you click
  **Refresh**. Nothing else reads them.
- **Scan** reads advertisements only and never connects to a robot.

## Config

The config file is `~/Library/Application Support/microduck-companion/config.json` on macOS and
`~/.config/microduck-companion/config.json` on Linux. **Open config file** in the menu opens it.
The file is mode 0600 because it holds the PIN.

```json
{
  "robot": "sky-gtc",
  "pin": null,
  "poll_minutes": 5,
  "show_battery_in_bar": true,
  "low_battery_percent": 20.0,
  "duckctl": null
}
```

The app looks for `duckctl` on `PATH`, in `~/.cargo/bin` and `~/.local/bin`, and in Homebrew's
directories. If yours is somewhere else, set `"duckctl"` to its full path. A GUI app does not read
your shell profile, so `DUCK_ROBOT` and `DUCK_PIN` set there are used only on the first run, and only
if the app was started from that shell.

## How it is built

- `src/main.rs` builds the tray icon and its menu.
- `src/duck.rs` runs `duckctl` from a single worker thread and parses its JSON replies.
- `src/platform.rs` handles dialogs, notifications and Terminal windows: `osascript` on macOS,
  `zenity`, `notify-send` and `$TERMINAL` on Linux.
- `src/config.rs` loads and saves the config file.

The icons come from the website's stickers (`duck-head-mark` and `duck-head-mark-open`). Both are
placed on one canvas the height of the open one. The closed duck is centred on it, so it lines up
with the other menu bar icons, and the head lifts slightly as the jaw drops.
