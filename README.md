# Microduck companion

<img src="assets/duck-head-full.png" width="140" align="right">

A microduck head in your menu bar (macOS) or system tray (Linux). It shows what your robot reports
about itself and puts the common `duckctl` commands one click away. Hover over it and the duck opens
its mouth.

## Install

You need **Rust**: `curl https://sh.rustup.rs -sSf | sh`.

### macOS

```sh
git clone git@github.com:pollen-robotics/microduck-companion.git
cd microduck-companion
./scripts/create-signing-identity.sh   # once per Mac, see below
./scripts/bundle-macos.sh
cp -r target/Microduck.app /Applications/
open /Applications/Microduck.app
```

The app brings its own duckctl. `bundle-macos.sh` takes the build that `uvx duckctl` runs, from its
PyPI wheel, at the version pinned at the top of the script (`DUCKCTL_VERSION`). It checks the
wheel's hash and puts the binary in `Microduck.app/Contents/MacOS/`. A duckctl you installed
yourself is not used, and none is needed. To follow a newer robot release, raise `DUCKCTL_VERSION`
and build again.

The first time it talks to the robot, macOS asks for Bluetooth and for Local Network. Say yes to
both.

macOS ties those two permissions to the app's signature. `create-signing-identity.sh` makes
"Microduck Local Signing", a self-signed certificate in your login keychain, and `bundle-macos.sh`
signs with it, so a rebuilt app keeps its permissions. Without the certificate, the app is signed
ad hoc and every rebuild asks again; until you answer, Bluetooth calls hang and Wi-Fi is refused.
`CODESIGN_IDENTITY` picks another identity, such as an Apple Development certificate.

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

On Linux the app does not bundle duckctl yet: install it yourself, with `uv tool install duckctl`
or [another way](https://github.com/pollen-robotics/microduck/blob/main/docs/robot/duckctl.md#getting-it).

On GNOME, tray icons need the
[AppIndicator extension](https://extensions.gnome.org/extension/615/appindicator-support/). To open
Terminal windows, the app tries `$TERMINAL` first, then the usual terminal emulators. Hovering does
not open the mouth on Linux, because the tray there does not report it.

### First run

The app scans for robots. If exactly one is in range, the app picks it. Otherwise, choose one under
**Robot → Scan for robots**.

A robot in secure mode refuses the PIN and only talks to a computer that holds its setup code. Add
it once under **Robot → Add setup code…**: a Terminal opens `duckctl setup-code add`, which scans the
QR on the robot's label with the camera or takes the pasted `md1:…` code. duckctl keeps the code
itself, in `~/.config/duckctl/setup-codes`, and finds it by the robot's name.

A robot that is not in secure mode uses a pairing PIN instead. If it has its own (`robotctl system
pin` on the robot shows it), set it under **Robot → Set PIN…**.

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
- Open the web console in a browser. `duckctl open` runs a small bridge to the robot until you
  press Ctrl-C, so it runs in a Terminal window: close that window to stop it. It needs the
  setup code.
- SSH in a Terminal
- Open a Terminal with `DUCK_ROBOT` and `DUCK_PIN` already exported
- **Run duckctl command…**: type any `duckctl` command and it runs in a Terminal
- Read a daemon's logs (`robotd`, `btd`, `configd`, `updaterd`, `padd`, `mediad`, `tofd`,
  `bluetooth`, `NetworkManager`)
- Check for and install updates
- Rename, reboot motors, or reboot the robot

Anything that restarts the robot or turns its torque off asks you to confirm first.

## Wi-Fi first

A robot in secure mode also answers on its Wi-Fi, the way the phone app reaches it: the app
connects to the robot's port 9444, proves the setup code, and sends the same calls it would send over
Bluetooth. A reading then takes a fraction of a second instead of about 5 s, and the robot's
Bluetooth is left alone. Readings, Quack, Stand up, skills and logs go over Wi-Fi when they can.
Anything else (rename, reboots, updates, the console, SSH) still uses `duckctl`. The menu says which
way the last reading went.

The app needs three things for Wi-Fi:

- The setup code, under **Robot → Add setup code…**.
- The robot's address. The app reads it from the robot's Bluetooth advertisement, or from a
  reading, and remembers it. You can also type it under **Robot → Wi-Fi address…**
  (`duckctl wifi status` shows it).
- Local Network permission. macOS asks the first time. If you missed it, turn **Microduck** on under
  System Settings → Privacy & Security → Local Network, then quit Microduck from its menu and open
  it again: a running app keeps the refusal until it restarts.

When Wi-Fi does not work (another network, a robot without a setup code), the app uses Bluetooth
and tries Wi-Fi again a minute later. The robot's Bluetooth does not cope well with connections
opened back to back, so the app waits at least 5 s between two `duckctl` runs.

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

`"duckctl"` set to a full path overrides the duckctl the app ships with. Otherwise the app uses the
one beside its own binary. Only when there is none there (on Linux) does it look on `PATH`, in
`~/.cargo/bin` and `~/.local/bin`, and in Homebrew's directories. A GUI app does not read
your shell profile, so `DUCK_ROBOT` and `DUCK_PIN` set there are used only on the first run, and only
if the app was started from that shell.

## How it is built

- `src/main.rs` builds the tray icon and its menu.
- `src/duck.rs` runs every call from a single worker thread: over the Wi-Fi lane when it can,
  with `duckctl` over Bluetooth otherwise. Every call is written to
  `~/Library/Logs/Microduck/duckctl.log`.
- `src/lane.rs` is the Wi-Fi lane: the setup code's handshake (`duck-auth`), then JSON-RPC lines.
- `src/platform.rs` handles dialogs, notifications and Terminal windows: `osascript` on macOS,
  `zenity`, `notify-send` and `$TERMINAL` on Linux.
- `src/config.rs` loads and saves the config file.

The icons come from the website's stickers (`duck-head-mark` and `duck-head-mark-open`). Both are
placed on one canvas the height of the open one. The closed duck is centred on it, so it lines up
with the other menu bar icons, and the head lifts slightly as the jaw drops.
