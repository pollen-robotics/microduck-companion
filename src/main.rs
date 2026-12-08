//! A microduck in the menu bar: what the robot says about itself, and the duckctl commands worth
//! a click.
//!
//! Light on the robot by construction. In the background there is one `health` read every few
//! minutes (or none, if polling is off); everything else — details, skills, actions — happens
//! because someone clicked. All of it goes through one worker, so the robot never sees two
//! connections from here at once.

mod config;
mod duck;
mod lane;
mod platform;

use chrono::{DateTime, Local};
use config::Config;
use duck::{Found, Job, Reply, Target};
use platform::sh_quote;
use serde_json::Value;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};
use tao::event::{Event, StartCause};
use tao::event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy};
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem, Submenu};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder, TrayIconEvent};

// Both on one canvas, heads aligned, so opening the mouth moves nothing else.
const ICON_PNG: &[u8] = include_bytes!("../assets/duck-head.png");
const ICON_OPEN_PNG: &[u8] = include_bytes!("../assets/duck-head-open.png");
const POLL_CHOICES: [u64; 5] = [0, 2, 5, 15, 30];
// The units `duckctl logs` accepts: the robot serves a fixed list, and refuses anything else.
const LOG_UNITS: [&str; 9] = ["robotd", "btd", "configd", "updaterd", "padd", "mediad", "tofd", "bluetooth", "NetworkManager"];
const INSTALL_DOCS: &str = "https://github.com/pollen-robotics/microduck/blob/main/docs/robot/duckctl.md#getting-it";

enum UserEvent {
    Menu(MenuEvent),
    Tray(TrayIconEvent),
    Reply(Reply),
    Tick,
    Answered(Ask, String),
}

/// A question asked in a dialog, carried back with its answer.
enum Ask {
    Pin,
    Robot,
    Rename,
    Command,
    Address,
    Confirmed(Action),
}

#[derive(Clone, Debug)]
enum Action {
    Refresh,
    Scan,
    Choose(String),
    EnterRobot,
    SetPin,
    AddSetupCode,
    SetAddress,
    Poll(u64),
    ToggleBattery,
    Quack,
    Init,
    Skill(String),
    Console,
    Ssh,
    Terminal,
    RunCommand,
    Logs(String),
    UpdateCheck,
    UpdateApply,
    Rename,
    RebootMotors,
    Reboot,
    OpenConfig,
    InstallDocs,
    Quit,
}

#[derive(Clone, Copy, PartialEq)]
enum Mood {
    Fine,
    Alert,
    Offline,
}

/// One duck in each mood.
struct Moods {
    fine: Icon,
    alert: Icon,
    offline: Icon,
}

/// The mouth opens while the pointer is over the duck, and while it is talking to the robot.
struct Icons {
    closed: Moods,
    open: Moods,
}

impl Icons {
    fn load() -> Self {
        Self { closed: Moods::load(ICON_PNG), open: Moods::load(ICON_OPEN_PNG) }
    }

    fn get(&self, mood: Mood, open: bool) -> Icon {
        let m = if open { &self.open } else { &self.closed };
        match mood {
            Mood::Fine => m.fine.clone(),
            Mood::Alert => m.alert.clone(),
            Mood::Offline => m.offline.clone(),
        }
    }
}

impl Moods {
    fn load(png: &[u8]) -> Self {
        let img = image::load_from_memory(png).expect("embedded icon").into_rgba8();
        let (w, h) = img.dimensions();
        let base = img.into_raw();

        // A red dot in the top-right corner, ringed in white so it reads on either menu bar.
        let mut alert = base.clone();
        let r = h as f32 * 0.22;
        let (cx, cy) = (w as f32 - r - 1.0, r + 1.0);
        for y in 0..h {
            for x in 0..w {
                let d = ((x as f32 - cx).powi(2) + (y as f32 - cy).powi(2)).sqrt();
                let px = &mut alert[((y * w + x) * 4) as usize..][..4];
                if d <= r - 2.0 {
                    px.copy_from_slice(&[230, 40, 40, 255]);
                } else if d <= r {
                    px.copy_from_slice(&[255, 255, 255, 255]);
                }
            }
        }

        // Grey and faded: the duck is not answering.
        let mut offline = base.clone();
        for px in offline.chunks_exact_mut(4) {
            let l = (0.3 * px[0] as f32 + 0.59 * px[1] as f32 + 0.11 * px[2] as f32) as u8;
            px[0] = l;
            px[1] = l;
            px[2] = l;
            px[3] = (px[3] as f32 * 0.45) as u8;
        }

        let icon = |rgba: Vec<u8>| Icon::from_rgba(rgba, w, h).expect("icon");
        Self { fine: icon(base), alert: icon(alert), offline: icon(offline) }
    }
}

struct App {
    cfg: Config,
    duckctl: Option<PathBuf>,
    worker: Sender<(Job, Target)>,
    proxy: EventLoopProxy<UserEvent>,
    tray: Option<TrayIcon>,
    icons: Icons,
    hovered: bool,
    actions: HashMap<MenuId, Action>,

    health: Option<Value>,
    health_at: Option<DateTime<Local>>,
    health_err: Option<String>,
    info: Option<Value>,
    version: Option<Value>,
    wifi: Option<Value>,
    skills: Vec<String>,
    found: Vec<Found>,
    last_result: Option<String>,
    busy: Option<String>,
    queued: usize,
    next_poll: Instant,
    pending_rename: Option<String>,
    low_battery_told: bool,
    unhealthy_told: bool,
    /// The robot's address when the last call went over its wifi lane; `None` for Bluetooth.
    over_wifi: Option<std::net::IpAddr>,
}

fn fmt_uptime(s: u64) -> String {
    match s {
        s if s < 3600 => format!("{} min", s / 60),
        s if s < 86400 => format!("{} h {} min", s / 3600, s % 3600 / 60),
        s => format!("{} d {} h", s / 86400, s % 86400 / 3600),
    }
}

impl App {
    fn target(&self) -> Option<Target> {
        let ip = self.cfg.robot.as_ref().and_then(|r| self.cfg.addresses.get(r).copied());
        Some(Target { duckctl: self.duckctl.clone()?, robot: self.cfg.robot.clone(), pin: self.cfg.pin.clone(), ip })
    }

    fn send(&mut self, job: Job) {
        let Some(t) = self.target() else {
            platform::notify("Microduck", "duckctl was not found. See the menu for how to install it.");
            return;
        };
        if self.worker.send((job, t)).is_ok() {
            self.queued += 1;
        }
    }

    fn robot_label(&self) -> String {
        self.cfg.robot.clone().unwrap_or_else(|| "first robot found".into())
    }

    fn mood(&self) -> Mood {
        if self.health_err.is_some() {
            return Mood::Offline;
        }
        match &self.health {
            None => Mood::Fine,
            Some(h) => {
                let low = h["battery"]["percent"].as_f64().is_some_and(|p| p < self.cfg.low_battery_percent);
                if h["healthy"].as_bool() == Some(false) || low { Mood::Alert } else { Mood::Fine }
            }
        }
    }

    /// Everything the menu shows, rebuilt whenever something changes. Cheap: it is a few dozen items.
    fn rebuild(&mut self) {
        let Some(tray) = &self.tray else { return };
        let mut actions = HashMap::new();
        let mut next = 0usize;
        let mut id = |a: Action| {
            next += 1;
            let id = MenuId::new(format!("a{next}"));
            actions.insert(id.clone(), a);
            id
        };
        let info = |text: &str| MenuItem::new(text, false, None);
        let item = |id: MenuId, text: &str, enabled: bool| MenuItem::with_id(id, text, enabled, None);
        let sep = PredefinedMenuItem::separator;
        let have = self.duckctl.is_some();

        let menu = Menu::new();

        // What the robot is.
        let mut title = self.robot_label();
        if let Some(v) = self.version.as_ref().and_then(|v| v["daemon_version"].as_str()) {
            title.push_str(&format!("  ·  {v}"));
        }
        if let Some(up) = self.info.as_ref().and_then(|i| i["uptime_seconds"].as_u64()) {
            title.push_str(&format!("  ·  up {}", fmt_uptime(up)));
        }
        let _ = menu.append(&info(&title));

        // How it is.
        if !have {
            let _ = menu.append(&info("duckctl not found"));
            let _ = menu.append(&item(id(Action::InstallDocs), "How to install duckctl…", true));
        } else if let Some(h) = &self.health {
            let pct = h["battery"]["percent"].as_f64().unwrap_or(f64::NAN);
            let volts = h["battery"]["volts"].as_f64().unwrap_or(f64::NAN);
            let _ = menu.append(&info(&format!("Battery {pct:.0}%  ·  {volts:.2} V")));
            let healthy = if h["healthy"].as_bool() == Some(true) { "Healthy" } else { "⚠︎ Not healthy" };
            let hz = h["control_loop"]["achieved_hz"].as_f64().unwrap_or(f64::NAN);
            let _ = menu.append(&info(&format!("{healthy}  ·  loop {hz:.1} Hz")));
            let cpu = h["cpu_temp_c"].as_f64().unwrap_or(f64::NAN);
            let motor = h["motors"]["max_c"].as_f64().unwrap_or(f64::NAN);
            let hottest = h["motors"]["hottest"].as_str().unwrap_or("?");
            let _ = menu.append(&info(&format!("CPU {cpu:.0} °C  ·  motors ≤ {motor:.0} °C ({hottest})")));
        } else if self.health_err.is_none() {
            let _ = menu.append(&info("No reading yet"));
        }
        if let Some(w) = &self.wifi {
            let text = match w["state"].as_str() {
                Some("connected") => format!(
                    "Wi-Fi {}  ·  {}  ·  {}%",
                    w["ssid"].as_str().unwrap_or("?"),
                    w["ip4"].as_str().unwrap_or("no address"),
                    w["signal"].as_u64().unwrap_or(0)
                ),
                other => format!("Wi-Fi {}", other.unwrap_or("unknown")),
            };
            let _ = menu.append(&info(&text));
        }
        if let Some(e) = &self.health_err {
            if duck::answered_instead(e).is_some() {
                let _ = menu.append(&info(&format!("{} is not in range", self.robot_label())));
                if !self.found.is_empty() {
                    let _ = menu.append(&info("Pick the robot you use under Robot below"));
                }
            } else {
                let _ = menu.append(&info(&format!("Unreachable: {}", truncate(e, 90))));
            }
        }
        let status = match (&self.busy, &self.health_at) {
            (Some(b), _) => format!("⋯ {b}"),
            (None, Some(t)) => match self.over_wifi {
                Some(ip) => format!("Read at {} over Wi-Fi ({ip})", t.format("%H:%M")),
                None => format!("Read at {} over Bluetooth", t.format("%H:%M")),
            },
            (None, None) => String::new(),
        };
        if !status.is_empty() {
            let _ = menu.append(&info(&status));
        }
        if let Some(r) = &self.last_result {
            let _ = menu.append(&info(&truncate(r, 70)));
        }
        let _ = menu.append(&item(id(Action::Refresh), "Refresh", have));

        let _ = menu.append(&sep());

        // Doing things.
        let _ = menu.append(&item(id(Action::Quack), "Quack", have));
        let _ = menu.append(&item(id(Action::Init), "Stand up (robot.init)", have));
        let skills = Submenu::new("Skills", have);
        let _ = skills.append(&info("The robot must be driving: press Start first"));
        if self.skills.is_empty() {
            let _ = skills.append(&info("Refresh to list this robot's skills"));
        }
        for s in &self.skills {
            let _ = skills.append(&item(id(Action::Skill(s.clone())), s, true));
        }
        let _ = menu.append(&skills);
        let _ = menu.append(&item(id(Action::Console), "Open console in browser (Terminal)", have));
        let _ = menu.append(&item(id(Action::Ssh), "SSH in Terminal", have));
        let _ = menu.append(&item(id(Action::Terminal), "Terminal with this robot", have));
        let _ = menu.append(&item(id(Action::RunCommand), "Run duckctl command…", have));
        let logs = Submenu::new("Logs", have);
        for u in LOG_UNITS {
            let _ = logs.append(&item(id(Action::Logs(u.into())), u, true));
        }
        let _ = menu.append(&logs);
        let updates = Submenu::new("Updates", have);
        let _ = updates.append(&item(id(Action::UpdateCheck), "Check for an update", true));
        let _ = updates.append(&item(id(Action::UpdateApply), "Install the latest…", true));
        let _ = menu.append(&updates);
        let more = Submenu::new("Maintenance", have);
        let _ = more.append(&item(id(Action::Rename), "Rename robot…", true));
        let _ = more.append(&item(id(Action::RebootMotors), "Reboot motors…", true));
        let _ = more.append(&item(id(Action::Reboot), "Reboot robot…", true));
        let _ = menu.append(&more);

        let _ = menu.append(&sep());

        // Settings.
        let robot = Submenu::new(format!("Robot: {}", self.robot_label()), have);
        for f in &self.found {
            let label = match &f.address {
                Some(a) => format!("{}  ({a})", f.name),
                None => f.name.clone(),
            };
            let chosen = self.cfg.robot.as_deref() == Some(f.name.as_str());
            let _ = robot.append(&CheckMenuItem::with_id(id(Action::Choose(f.name.clone())), label, true, chosen, None));
        }
        if !self.found.is_empty() {
            let _ = robot.append(&sep());
        }
        let _ = robot.append(&item(id(Action::Scan), "Scan for robots", true));
        let _ = robot.append(&item(id(Action::EnterRobot), "Enter a name…", true));
        // A robot in secure mode refuses the PIN and wants its setup code, which duckctl keeps
        // itself (~/.config/duckctl/setup-codes) and finds by the robot's name.
        let _ = robot.append(&item(id(Action::AddSetupCode), "Add setup code… (secure mode)", true));
        let address = self.cfg.robot.as_ref().and_then(|r| self.cfg.addresses.get(r));
        let address_label = match address {
            Some(a) => format!("Wi-Fi address… ({a})"),
            None => "Wi-Fi address… (not known yet)".to_string(),
        };
        let _ = robot.append(&item(id(Action::SetAddress), &address_label, true));
        let pin_label = if self.cfg.pin.is_some() { "Change PIN…" } else { "Set PIN… (default 000000)" };
        let _ = robot.append(&item(id(Action::SetPin), pin_label, true));
        let _ = menu.append(&robot);

        let poll = Submenu::new("Background check", true);
        for m in POLL_CHOICES {
            let label = if m == 0 { "Off — only when asked".to_string() } else { format!("Health every {m} min") };
            let _ = poll.append(&CheckMenuItem::with_id(id(Action::Poll(m)), label, true, self.cfg.poll_minutes == m, None));
        }
        let _ = menu.append(&poll);
        let _ = menu.append(&CheckMenuItem::with_id(
            id(Action::ToggleBattery),
            "Battery in menu bar",
            true,
            self.cfg.show_battery_in_bar,
            None,
        ));
        let _ = menu.append(&item(id(Action::OpenConfig), "Open config file", true));
        let _ = menu.append(&sep());
        let _ = menu.append(&item(id(Action::Quit), "Quit", true));

        tray.set_menu(Some(Box::new(menu)));
        let bar = match (&self.health, self.cfg.show_battery_in_bar && self.health_err.is_none()) {
            (Some(h), true) => h["battery"]["percent"].as_f64().map(|p| format!("{p:.0}%")),
            _ => None,
        };
        tray.set_title(bar.as_deref());
        let _ = tray.set_tooltip(Some(format!("Microduck — {}", self.robot_label())));
        self.actions = actions;
        self.refresh_icon();
    }

    fn refresh_icon(&self) {
        if let Some(tray) = &self.tray {
            let _ = tray.set_icon(Some(self.icons.get(self.mood(), self.hovered || self.busy.is_some())));
        }
    }

    /// A shell command line running duckctl against the chosen robot, for a terminal.
    fn duck_line(&self, args: &str) -> String {
        let exe = self.duckctl.as_ref().map(|p| p.to_string_lossy().into_owned()).unwrap_or("duckctl".into());
        let mut line = format!("PATH={} ", sh_quote(&duck::child_path().to_string_lossy()));
        line.push_str(&format!("DUCK_ROBOT={} ", sh_quote(self.cfg.robot.as_deref().unwrap_or(""))));
        if let Some(pin) = &self.cfg.pin {
            line.push_str(&format!("DUCK_PIN={} ", sh_quote(pin)));
        }
        line.push_str(&sh_quote(&exe));
        line.push(' ');
        line.push_str(args);
        line
    }

    fn ask(&self, ask: Ask, message: String, default: String, hidden: bool) {
        let proxy = self.proxy.clone();
        std::thread::spawn(move || {
            if let Some(answer) = platform::prompt(&message, &default, hidden) {
                let _ = proxy.send_event(UserEvent::Answered(ask, answer));
            }
        });
    }

    fn confirm(&self, action: Action, message: &str, button: &str) {
        let (proxy, message, button) = (self.proxy.clone(), message.to_string(), button.to_string());
        std::thread::spawn(move || {
            if platform::confirm(&message, &button) {
                let _ = proxy.send_event(UserEvent::Answered(Ask::Confirmed(action), String::new()));
            }
        });
    }

    fn run(&mut self, label: &str, args: &[&str]) {
        self.send(Job::Run { label: label.into(), args: args.iter().map(|s| s.to_string()).collect(), rpc: None });
    }

    /// The same, with the JSON-RPC call it amounts to, so it can go over wifi.
    fn run_rpc(&mut self, label: &str, args: &[&str], method: &str, params: Value) {
        self.send(Job::Run {
            label: label.into(),
            args: args.iter().map(|s| s.to_string()).collect(),
            rpc: Some((method.into(), params)),
        });
    }

    fn robot_changed(&mut self) {
        self.cfg.save();
        self.health = None;
        self.health_err = None;
        self.health_at = None;
        self.info = None;
        self.version = None;
        self.wifi = None;
        self.skills.clear();
        self.send(Job::Health);
        self.send(Job::Details);
        self.next_poll = self.poll_after();
    }

    fn poll_after(&self) -> Instant {
        Instant::now() + Duration::from_secs(self.cfg.poll_minutes.max(1) * 60)
    }

    fn act(&mut self, action: Action, control_flow: &mut ControlFlow) {
        match action {
            Action::Refresh => {
                self.send(Job::Health);
                self.send(Job::Details);
                self.next_poll = self.poll_after();
            }
            Action::Scan => self.send(Job::Scan),
            Action::Choose(name) => {
                self.cfg.robot = Some(name);
                self.robot_changed();
            }
            Action::EnterRobot => self.ask(
                Ask::Robot,
                "The robot's advertised name, e.g. duck-c51b. Empty for the first robot found.".into(),
                self.cfg.robot.clone().unwrap_or_default(),
                false,
            ),
            Action::SetPin => self.ask(
                Ask::Pin,
                "The robot's six-digit pairing PIN (robotctl system pin on the robot). Empty for the default.".into(),
                String::new(),
                true,
            ),
            Action::Poll(m) => {
                self.cfg.poll_minutes = m;
                self.cfg.save();
                self.next_poll = self.poll_after();
            }
            Action::ToggleBattery => {
                self.cfg.show_battery_in_bar = !self.cfg.show_battery_in_bar;
                self.cfg.save();
            }
            Action::Quack => self.run_rpc("quack", &["quack"], "robot.sound", serde_json::json!({"tag": "chirp"})),
            Action::Init => self.run_rpc("stand up", &["call", "robot.init"], "robot.init", serde_json::json!({})),
            Action::Skill(s) => self.run_rpc(&format!("do {s}"), &["do", &s], "robot.do", serde_json::json!({"skill": s})),
            // `open` runs a local bridge to the robot's gateway until Ctrl-C, so it gets a Terminal of
            // its own rather than the queue, which it would hold for as long as the page is open.
            Action::Console => platform::terminal(&self.duck_line("open")),
            Action::AddSetupCode => platform::terminal(&self.duck_line("setup-code add")),
            Action::SetAddress => {
                let robot = self.robot_label();
                let known = self.cfg.robot.as_ref().and_then(|r| self.cfg.addresses.get(r)).map(|a| a.to_string());
                self.ask(
                    Ask::Address,
                    format!("{robot}'s IP address on this network, for the Wi-Fi connection (duckctl wifi status shows it). Empty to forget it."),
                    known.unwrap_or_default(),
                    false,
                )
            }
            Action::Ssh => platform::terminal(&self.duck_line("ssh")),
            Action::Terminal => {
                let mut script = String::new();
                script.push_str(&format!("export PATH={}; ", sh_quote(&duck::child_path().to_string_lossy())));
                script.push_str(&format!("export DUCK_ROBOT={}; ", sh_quote(self.cfg.robot.as_deref().unwrap_or(""))));
                if let Some(pin) = &self.cfg.pin {
                    script.push_str(&format!("export DUCK_PIN={}; ", sh_quote(pin)));
                }
                script.push_str(&format!("clear; echo 'duckctl now talks to {}.'", self.robot_label()));
                platform::terminal(&script);
            }
            Action::RunCommand => self.ask(Ask::Command, "duckctl …  (e.g. policy list, update log, logs robotd -n 50)".into(), String::new(), false),
            Action::Logs(unit) => self.send(Job::Logs { unit }),
            Action::UpdateCheck => platform::terminal(&self.duck_line("update check")),
            Action::UpdateApply => self.confirm(
                Action::UpdateApply,
                "Install the latest release on the robot? Progress shows in a Terminal window; the robot restarts its daemons at the end.",
                "Install",
            ),
            Action::Rename => self.ask(Ask::Rename, "New name for the robot (up to 24 characters)".into(), self.cfg.robot.clone().unwrap_or_default(), false),
            Action::RebootMotors => self.confirm(
                Action::RebootMotors,
                "Torque goes off on every joint first: hold the robot or have it lying down. It stays limp until Start or Stand up.",
                "Reboot motors",
            ),
            Action::Reboot => self.confirm(Action::Reboot, &format!("Reboot {}?", self.robot_label()), "Reboot"),
            Action::OpenConfig => {
                self.cfg.save();
                platform::open(&config::path().to_string_lossy());
            }
            Action::InstallDocs => platform::open(INSTALL_DOCS),
            Action::Quit => *control_flow = ControlFlow::Exit,
        }
    }

    fn confirmed(&mut self, action: Action) {
        match action {
            Action::UpdateApply => platform::terminal(&self.duck_line("update apply")),
            Action::RebootMotors => self.run("reboot motors", &["reboot-motors"]),
            Action::Reboot => self.run("reboot", &["reboot"]),
            _ => {}
        }
    }

    fn answered(&mut self, ask: Ask, answer: String) {
        let answer = answer.trim().to_string();
        match ask {
            Ask::Confirmed(action) => self.confirmed(action),
            Ask::Pin => {
                if !answer.is_empty() && !(answer.len() == 6 && answer.chars().all(|c| c.is_ascii_digit())) {
                    platform::notify("Microduck", "A PIN is six digits.");
                    return;
                }
                self.cfg.pin = (!answer.is_empty()).then_some(answer);
                self.cfg.save();
            }
            Ask::Robot => {
                self.cfg.robot = (!answer.is_empty()).then_some(answer);
                self.robot_changed();
            }
            Ask::Rename => {
                if answer.is_empty() || self.cfg.robot.as_deref() == Some(answer.as_str()) {
                    return;
                }
                self.pending_rename = Some(answer.clone());
                self.run("rename", &["name", &answer]);
            }
            Ask::Address => {
                let Some(robot) = self.cfg.robot.clone() else {
                    platform::notify("Microduck", "Choose a robot first.");
                    return;
                };
                if answer.is_empty() {
                    self.cfg.addresses.remove(&robot);
                } else {
                    match answer.parse() {
                        Ok(ip) => {
                            self.cfg.addresses.insert(robot, ip);
                        }
                        Err(_) => {
                            platform::notify("Microduck", "That is not an IP address.");
                            return;
                        }
                    }
                }
                self.cfg.save();
                self.send(Job::Health);
                self.send(Job::Details);
            }
            Ask::Command => {
                if !answer.is_empty() {
                    // Typed by the user, for their shell: passed through as written.
                    let args = answer.strip_prefix("duckctl ").unwrap_or(&answer);
                    platform::terminal(&self.duck_line(args));
                }
            }
        }
    }

    fn replied(&mut self, reply: Reply) {
        match reply {
            Reply::Busy(b) => {
                if b.is_none() {
                    self.queued = self.queued.saturating_sub(1);
                }
                self.busy = b;
            }
            Reply::Health(Ok(h)) => {
                self.health_err = None;
                self.health_at = Some(Local::now());
                self.tell_about(&h);
                self.health = Some(h);
            }
            Reply::Health(Err(e)) => {
                self.offer_instead(&e);
                self.health_err = Some(e);
            }
            Reply::Details { info, version, wifi, skills, error } => {
                self.info = info.or(self.info.take());
                self.version = version.or(self.version.take());
                self.wifi = wifi.or(self.wifi.take());
                if let Some(s) = skills {
                    self.skills = s;
                }
                if let Some(e) = error {
                    self.offer_instead(&e);
                    self.last_result = Some(format!("Some details failed: {e}"));
                }
            }
            Reply::Scan(Ok(found)) => {
                if found.is_empty() {
                    platform::notify("Microduck", "No robot in range.");
                }
                // A first launch with exactly one robot around needs no choosing.
                let adopt = self.cfg.robot.is_none() && found.len() == 1;
                self.found = found;
                if adopt {
                    self.cfg.robot = Some(self.found[0].name.clone());
                    self.robot_changed();
                }
            }
            Reply::Scan(Err(e)) => platform::notify("Microduck — scan failed", &e),
            Reply::Ran { label, result } => {
                let rename = if label == "rename" { self.pending_rename.take() } else { None };
                match result {
                    Ok(out) => {
                        if let Some(name) = rename {
                            self.cfg.robot = Some(name);
                            self.cfg.save();
                        }
                        self.last_result = Some(format!("✓ {label}: {out}"));
                    }
                    Err(e) => {
                        platform::notify(&format!("Microduck — {label} failed"), &e);
                        self.last_result = Some(format!("✗ {label}: {e}"));
                    }
                }
            }
            Reply::Path(p) => {
                self.over_wifi = p;
                // Remembered, so the next start goes straight to wifi.
                if let (Some(ip), Some(robot)) = (p, self.cfg.robot.clone()) {
                    if self.cfg.addresses.get(&robot) != Some(&ip) {
                        self.cfg.addresses.insert(robot, ip);
                        self.cfg.save();
                    }
                }
            }
            Reply::Logs { unit, result } => match result {
                Ok(path) => platform::open(&path.to_string_lossy()),
                Err(e) => platform::notify(&format!("Microduck — {unit} logs"), &e),
            },
        }
        self.rebuild();
    }

    /// The chosen robot was not in range: list the robots that answered under Robot, so the
    /// right one is a click away. Their addresses are unknown until a scan.
    fn offer_instead(&mut self, error: &str) {
        let Some(names) = duck::answered_instead(error) else { return };
        for name in names {
            if !self.found.iter().any(|f| f.name == name) {
                self.found.push(Found { name, address: None });
            }
        }
    }

    /// Notifications, once per episode rather than once per reading.
    fn tell_about(&mut self, h: &Value) {
        let name = self.robot_label();
        if let Some(p) = h["battery"]["percent"].as_f64() {
            if p < self.cfg.low_battery_percent && !self.low_battery_told {
                platform::notify(&format!("{name}: battery low"), &format!("{p:.0}% left."));
                self.low_battery_told = true;
            } else if p > self.cfg.low_battery_percent + 5.0 {
                self.low_battery_told = false;
            }
        }
        match h["healthy"].as_bool() {
            Some(false) if !self.unhealthy_told => {
                platform::notify(&format!("{name} is not healthy"), "Open the menu, or run duckctl health, for what is wrong.");
                self.unhealthy_told = true;
            }
            Some(true) => self.unhealthy_told = false,
            _ => {}
        }
    }

    fn tick(&mut self) {
        // Never stack a poll on top of work already queued: that is when the robot is busiest.
        if self.cfg.poll_minutes > 0 && Instant::now() >= self.next_poll && self.queued == 0 && self.duckctl.is_some() {
            self.send(Job::Health);
            self.next_poll = self.poll_after();
        }
    }

    fn start(&mut self) {
        self.tray = Some(
            TrayIconBuilder::new()
                .with_icon(self.icons.get(Mood::Fine, false))
                .with_tooltip("Microduck")
                .build()
                .expect("tray icon"),
        );
        self.rebuild();
        if self.duckctl.is_none() {
            return;
        }
        if self.cfg.robot.is_some() {
            self.send(Job::Health);
            self.send(Job::Details);
        } else {
            self.send(Job::Scan);
        }
        self.next_poll = self.poll_after();
    }
}

fn truncate(s: &str, n: usize) -> String {
    let s = s.lines().next().unwrap_or("");
    if s.chars().count() <= n { s.to_string() } else { format!("{}…", s.chars().take(n).collect::<String>()) }
}

fn main() {
    #[allow(unused_mut)]
    let mut event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    #[cfg(target_os = "macos")]
    {
        // A menu bar item and nothing else: no Dock icon, no app menu.
        use tao::platform::macos::{ActivationPolicy, EventLoopExtMacOS};
        event_loop.set_activation_policy(ActivationPolicy::Accessory);
    }

    let proxy = event_loop.create_proxy();
    let p = proxy.clone();
    MenuEvent::set_event_handler(Some(move |e| {
        let _ = p.send_event(UserEvent::Menu(e));
    }));
    let p = proxy.clone();
    TrayIconEvent::set_event_handler(Some(move |e| {
        let _ = p.send_event(UserEvent::Tray(e));
    }));
    let p = proxy.clone();
    let worker = duck::spawn(move |r| {
        let _ = p.send_event(UserEvent::Reply(r));
    });
    let p = proxy.clone();
    std::thread::spawn(move || loop {
        std::thread::sleep(Duration::from_secs(15));
        if p.send_event(UserEvent::Tick).is_err() {
            break;
        }
    });

    let cfg = Config::load();
    let duckctl = duck::find_duckctl(cfg.duckctl.as_deref());
    let mut app = App {
        duckctl,
        worker,
        proxy,
        tray: None,
        icons: Icons::load(),
        hovered: false,
        actions: HashMap::new(),
        health: None,
        health_at: None,
        health_err: None,
        info: None,
        version: None,
        wifi: None,
        skills: Vec::new(),
        found: Vec::new(),
        last_result: None,
        busy: None,
        queued: 0,
        next_poll: Instant::now(),
        pending_rename: None,
        low_battery_told: false,
        unhealthy_told: false,
        over_wifi: None,
        cfg,
    };

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;
        match event {
            // The tray has to be made once the loop runs, or macOS never shows it.
            Event::NewEvents(StartCause::Init) => app.start(),
            Event::UserEvent(UserEvent::Menu(e)) => {
                if let Some(action) = app.actions.get(&e.id).cloned() {
                    app.act(action, control_flow);
                    app.rebuild();
                }
            }
            // Enter and Leave come on macOS and Windows; Linux's AppIndicator sends neither.
            Event::UserEvent(UserEvent::Tray(e)) => {
                let hovered = match e {
                    TrayIconEvent::Enter { .. } => true,
                    TrayIconEvent::Leave { .. } => false,
                    _ => return,
                };
                if hovered != app.hovered {
                    app.hovered = hovered;
                    app.refresh_icon();
                }
            }
            Event::UserEvent(UserEvent::Reply(r)) => app.replied(r),
            Event::UserEvent(UserEvent::Answered(ask, answer)) => {
                app.answered(ask, answer);
                app.rebuild();
            }
            Event::UserEvent(UserEvent::Tick) => app.tick(),
            _ => {}
        }
    });
}
