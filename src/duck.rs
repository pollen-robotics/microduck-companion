//! Everything that talks to the robot goes through one worker, one call at a time.
//!
//! When the robot is in secure mode and on this network, calls go over its wifi lane
//! ([`crate::lane`]): milliseconds each, and the robot's Bluetooth is left alone. Otherwise, and
//! for whatever the lane does not carry, a call is a `duckctl` command, which is one Bluetooth
//! connection — scan, connect, authenticate, ask, disconnect. Either way there is exactly one
//! worker thread and a queue in front of it, so two calls never race, and nothing here ever loops
//! on the robot.

use crate::lane::{Lane, Outcome};
use serde_json::json;
use std::net::IpAddr;
use serde_json::Value;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{channel, Sender};
use std::time::{Duration, Instant};

/// Who to talk to and with what. Sent with every job so a change in settings applies to the
/// next one without restarting the worker.
#[derive(Clone, Debug)]
pub struct Target {
    pub duckctl: PathBuf,
    pub robot: Option<String>,
    pub pin: Option<String>,
    /// Where the robot was last reached over wifi, remembered across restarts or entered.
    pub ip: Option<IpAddr>,
}

#[derive(Debug)]
pub enum Job {
    Health,
    /// Name, release, wifi and skills: what changes rarely, so it is read once and on request.
    Details,
    /// Advertisements only: the robot is not connected to.
    Scan,
    /// `rpc` is the same call as a JSON-RPC method and params, for the wifi lane; `None` keeps
    /// it on duckctl.
    Run { label: String, args: Vec<String>, rpc: Option<(String, Value)> },
    Logs { unit: String },
}

#[derive(Clone, Debug)]
pub struct Found {
    pub name: String,
    pub address: Option<String>,
}

#[derive(Debug)]
pub enum Reply {
    Busy(Option<String>),
    Health(Result<Value, String>),
    Details { info: Option<Value>, version: Option<Value>, wifi: Option<Value>, skills: Option<Vec<String>>, error: Option<String> },
    Scan(Result<Vec<Found>, String>),
    Ran { label: String, result: Result<String, String> },
    Logs { unit: String, result: Result<PathBuf, String> },
    /// How the last call reached the robot: its address when over wifi, `None` for Bluetooth.
    Path(Option<IpAddr>),
}

/// The directory of the app's own binary: on macOS, the bundle's `Contents/MacOS`, which holds the
/// duckctl the app ships with.
fn own_dir() -> Option<PathBuf> {
    std::env::current_exe().ok()?.canonicalize().ok()?.parent().map(Path::to_path_buf)
}

/// Where duckctl is looked for: beside the app first, then where it usually lives. A GUI app's
/// PATH is launchd's, which has none of those.
fn search_dirs() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = own_dir().into_iter().collect();
    if let Some(path) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&path));
    }
    if let Some(home) = dirs::home_dir() {
        dirs.push(home.join(".cargo/bin"));
        dirs.push(home.join(".local/bin"));
    }
    dirs.push("/opt/homebrew/bin".into());
    dirs.push("/usr/local/bin".into());
    dirs.push("/home/linuxbrew/.linuxbrew/bin".into());
    dirs
}

pub fn find_duckctl(configured: Option<&Path>) -> Option<PathBuf> {
    if let Some(p) = configured {
        return p.exists().then(|| p.to_path_buf());
    }
    search_dirs().into_iter().map(|d| d.join("duckctl")).find(|p| p.is_file())
}

/// PATH for children: duckctl's `ssh` and `scp` need to find those too.
pub fn child_path() -> std::ffi::OsString {
    std::env::join_paths(search_dirs()).unwrap_or_default()
}

pub fn base_args(t: &Target) -> Vec<String> {
    match &t.robot {
        Some(name) => vec!["--name".into(), name.clone()],
        None => vec![],
    }
}

struct Output {
    ok: bool,
    stdout: String,
    stderr: String,
}

/// Runs duckctl and gives up after `limit`. duckctl has its own silence timeouts; this is the
/// backstop for a hang that never reaches them, so the queue can never wedge.
fn run(t: &Target, args: &[String], limit: Duration) -> Result<Output, String> {
    let mut cmd = Command::new(&t.duckctl);
    cmd.args(base_args(t)).args(args);
    cmd.env("PATH", child_path());
    // An empty DUCK_ROBOT stops a stray inherited one from overriding the choice made here.
    cmd.env("DUCK_ROBOT", "");
    match &t.pin {
        Some(pin) => cmd.env("DUCK_PIN", pin),
        None => cmd.env_remove("DUCK_PIN"),
    };
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| format!("could not start duckctl: {e}"))?;

    // Drain both pipes on their own threads so a chatty command cannot fill one and stall.
    let mut so = child.stdout.take().unwrap();
    let mut se = child.stderr.take().unwrap();
    let so = std::thread::spawn(move || { let mut s = String::new(); let _ = so.read_to_string(&mut s); s });
    let se = std::thread::spawn(move || { let mut s = String::new(); let _ = se.read_to_string(&mut s); s });

    let start = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
            break Some(status);
        }
        if start.elapsed() > limit {
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    let stdout = so.join().unwrap_or_default();
    let stderr = se.join().unwrap_or_default();
    log_call(&[vec![t.duckctl.to_string_lossy().into_owned()], base_args(t), args.to_vec()].concat(), start.elapsed(), status.map(|s| s.to_string()), &stdout, &stderr);
    match status {
        None => Err(format!("duckctl gave no answer in {}s", limit.as_secs())),
        Some(s) => Ok(Output { ok: s.success(), stdout, stderr }),
    }
}

/// Where every duckctl call is written down: `~/Library/Logs/Microduck/duckctl.log` on macOS,
/// the state directory on Linux. A menu bar app has no console, so this is what says why a
/// reading failed.
pub fn log_path() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    let dir = dirs::home_dir()?.join("Library/Logs/Microduck");
    #[cfg(not(target_os = "macos"))]
    let dir = dirs::state_dir().or_else(dirs::cache_dir)?.join("microduck-companion");
    std::fs::create_dir_all(&dir).ok()?;
    Some(dir.join("duckctl.log"))
}

pub(crate) fn log_call(args: &[String], took: Duration, status: Option<String>, stdout: &str, stderr: &str) {
    use std::io::Write;
    let Some(path) = log_path() else { return };
    // Kept small: started over once it passes 1 MB.
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > 1 << 20) {
        let _ = std::fs::remove_file(&path);
    }
    let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) else { return };
    let cut = |s: &str, n: usize| if s.len() > n { format!("{}…", &s[..s.floor_char_boundary(n)]) } else { s.to_string() };
    let _ = writeln!(
        f,
        "--- {} {} ({:.1}s, {})\n{}{}",
        chrono::Local::now().format("%Y-%m-%d %H:%M:%S"),
        args.join(" "),
        took.as_secs_f64(),
        status.unwrap_or_else(|| "killed after the time limit".into()),
        if stdout.trim().is_empty() { String::new() } else { format!("stdout: {}\n", cut(stdout.trim(), 1500)) },
        if stderr.trim().is_empty() { String::new() } else { format!("stderr: {}\n", cut(stderr.trim(), 3000)) },
    );
}

/// duckctl's diagnosis: the first line of its error. The error comes after the progress lines
/// (`scanning…`, `·`), and it is followed by paragraphs of hints and the devices the radio saw,
/// so its *first* line is the one that says what went wrong.
fn diagnosis(out: &Output) -> String {
    if let Ok(v) = serde_json::from_str::<Value>(&out.stdout) {
        if let Some(msg) = v["error"]["message"].as_str() {
            return msg.to_string();
        }
    }
    diagnosis_in(&out.stderr).unwrap_or("duckctl failed").to_string()
}

fn diagnosis_in(stderr: &str) -> Option<&str> {
    stderr.lines().map(str::trim).find(|l| {
        !l.is_empty()
            && !l.starts_with('·')
            && !l.starts_with("scanning")
            && !l.starts_with("connecting")
            // Notes duckctl prints on its way to the robot, not failures.
            && !l.ends_with("remembered from the last run")
            && !l.ends_with("which it was renamed to")
    })
}

/// The robots that did answer, when the chosen one was not in range:
/// `no robot named "x" in range. These answered to the duck service: a, b, c`.
pub fn answered_instead(error: &str) -> Option<Vec<String>> {
    if !error.starts_with("no robot named") {
        return None;
    }
    let (_, list) = error.split_once("These answered to the duck service:")?;
    let mut names: Vec<String> = Vec::new();
    for n in list.split(',').map(str::trim).filter(|n| !n.is_empty()) {
        if !names.iter().any(|m| m == n) {
            names.push(n.to_string());
        }
    }
    Some(names)
}

/// A duckctl JSON-RPC reply's `result`.
fn result_of(out: &Output) -> Result<Value, String> {
    if !out.ok {
        return Err(diagnosis(out));
    }
    let v: Value = serde_json::from_str(&out.stdout).map_err(|_| diagnosis(out))?;
    if v.get("error").is_some() {
        return Err(diagnosis(out));
    }
    Ok(v["result"].clone())
}

/// `scan`'s listing:
/// ```text
/// 1 robot(s) advertising the duck service:
///   aa:bb:cc:dd:ee:ff duck-c51b — 192.168.1.42, 1 service(s)  ← DUCK_ROBOT
/// ```
fn parse_scan(text: &str) -> Vec<Found> {
    let mut found = Vec::new();
    let mut inside = false;
    for line in text.lines() {
        if line.contains("advertising the duck service") {
            inside = true;
            continue;
        }
        if !inside {
            continue;
        }
        if line.trim().is_empty() {
            break;
        }
        let (left, right) = line.split_once('—').unwrap_or((line, ""));
        // Skip the device id; the name is the next word. "radxa-zero3 [duck-c51b]" answers to either.
        let Some(name) = left.split_whitespace().nth(1) else { continue };
        let address = right
            .split(',')
            .next()
            .map(str::trim)
            .filter(|a| a.parse::<std::net::Ipv4Addr>().is_ok())
            .map(String::from);
        found.push(Found { name: name.to_string(), address });
    }
    found
}

fn skill_names(v: &Value) -> Vec<String> {
    let mut names: Vec<String> = v["skills"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| s["name"].as_str().map(String::from))
        .collect();
    names.extend(v["built_in"].as_array().into_iter().flatten().filter_map(|s| s.as_str().map(String::from)));
    names
}

const SHORT: Duration = Duration::from_secs(45);
const LONG: Duration = Duration::from_secs(120);
/// A lane call is milliseconds; this only bounds a robot that stopped answering.
const LANE_BUDGET: Duration = Duration::from_secs(15);
/// The API version this app reads replies as. Only `hello` carries it, and a robot of another
/// version still answers: the fields read here have been stable across them.
const API_VERSION: u32 = 72;
/// Bluetooth connections opened back to back are what the robot's radio copes with worst: the
/// second one can fail to encrypt, and the robot can then stop advertising until it is rebooted.
/// So consecutive duckctl runs are spaced by at least this.
const BLE_GAP: Duration = Duration::from_secs(5);

/// The worker's state: the wifi lane, and when the last Bluetooth connection ended.
struct Worker {
    lane: Lane,
    last_ble: Option<Instant>,
    /// Whether the last call went over wifi.
    over_wifi: bool,
}

impl Worker {
    /// Runs duckctl, keeping [`BLE_GAP`] between Bluetooth runs.
    fn duckctl(&mut self, t: &Target, args: &[String], limit: Duration) -> Result<Output, String> {
        if let Some(wait) = self.last_ble.map(|at| BLE_GAP.saturating_sub(at.elapsed())) {
            std::thread::sleep(wait);
        }
        self.over_wifi = false;
        let out = run(t, args, limit);
        self.last_ble = Some(Instant::now());
        out
    }

    fn duckctl_call(&mut self, t: &Target, args: &[&str], limit: Duration) -> Result<Value, String> {
        let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        let out = self.duckctl(t, &args, limit)?;
        result_of(&out)
    }

    /// The robot's address, when the lane could use one and none is known: the one remembered,
    /// else the one its advertisement carries. `scan` only listens, for eight seconds at most, so
    /// even a robot whose Bluetooth is wedged costs no more than that.
    fn find_address(&mut self, t: &Target) {
        // An address set in the menu, or remembered, wins over one learned in this run.
        self.lane.learn_ip(t.ip);
        if self.lane.ip().is_some() {
            return;
        }
        if self.lane.ip().is_some() || !self.lane.possible() {
            return;
        }
        let Some(robot) = &t.robot else { return };
        let bare = Target { robot: None, ..t.clone() };
        if let Ok(out) = self.duckctl(&bare, &["scan".into()], SHORT) {
            let found = parse_scan(&format!("{}\n{}", out.stdout, out.stderr));
            let address = found.iter().find(|f| &f.name == robot).and_then(|f| f.address.as_deref());
            self.lane.learn_ip(address.and_then(|a| a.parse().ok()));
        }
    }

    /// A read: over wifi when the lane carries it, else over Bluetooth with duckctl.
    fn read(&mut self, t: &Target, method: &str, params: Value, args: &[&str]) -> Result<Value, String> {
        if let Some(Outcome::Answer(r)) = self.lane.call(method, params, LANE_BUDGET) {
            self.over_wifi = true;
            return r;
        }
        // No lane, or it went away under the call: asking a read again is harmless.
        self.duckctl_call(t, args, SHORT)
    }

    fn handle(&mut self, job: Job, t: &Target) -> Reply {
        self.lane.set_robot(t.robot.as_deref());
        if !matches!(job, Job::Scan) {
            self.find_address(t);
        }
        match job {
            Job::Health => {
                let mut r = self.read(t, "robot.health", json!({}), &["health"]);
                // Bluetooth on a Mac drops the odd first connection; one quiet retry, never more.
                // Not when the robot is not in range: a second scan would not find it either.
                let retry = r.as_ref().is_err_and(|e| {
                    !self.over_wifi
                        && answered_instead(e).is_none()
                        && !e.starts_with("no robot found")
                        && !e.starts_with("duckctl gave no answer")
                });
                if retry {
                    r = self.read(t, "robot.health", json!({}), &["health"]);
                }
                Reply::Health(r)
            }
            Job::Details => {
                let mut error: Option<String> = None;
                let mut get = |w: &mut Self, method: &str, params: Value, args: &[&str]| {
                    // After one failure the rest would fail the same way, each after a full scan.
                    if error.is_some() {
                        return None;
                    }
                    match w.read(t, method, params, args) {
                        Ok(v) => Some(v),
                        Err(e) => {
                            error = Some(e);
                            None
                        }
                    }
                };
                let info = get(self, "system.info", json!({}), &["info"]);
                let version = get(
                    self,
                    "hello",
                    json!({"api_version": API_VERSION, "client": "microduck-companion"}),
                    &["version"],
                );
                let wifi = get(self, "net.status", json!({}), &["wifi", "status"]);
                let skills = get(self, "robot.skills", json!({}), &["policy", "skills"]).map(|v| skill_names(&v));
                // The address the robot reports is where the lane goes next.
                self.lane.learn_ip(wifi.as_ref().and_then(|w| w["ip4"].as_str()).and_then(|a| a.parse().ok()));
                Reply::Details { info, version, wifi, skills, error }
            }
            Job::Scan => {
                // `scan` takes no --name, and lists every robot whatever DUCK_ROBOT says.
                let bare = Target { robot: None, ..t.clone() };
                let found = self
                    .duckctl(&bare, &["scan".into()], SHORT)
                    .map(|o| parse_scan(&format!("{}\n{}", o.stdout, o.stderr)));
                if let (Ok(found), Some(robot)) = (&found, &t.robot) {
                    let address = found.iter().find(|f| &f.name == robot).and_then(|f| f.address.as_deref());
                    self.lane.learn_ip(address.and_then(|a| a.parse().ok()));
                }
                Reply::Scan(found)
            }
            Job::Run { label, args, rpc } => {
                if let Some((method, params)) = &rpc {
                    match self.lane.call(method, params.clone(), LANE_BUDGET) {
                        Some(Outcome::Answer(r)) => {
                            self.over_wifi = true;
                            return Reply::Ran { label, result: r.map(|v| summarize_result(&v)) };
                        }
                        // Sent, and no answer: it may have happened, so it is not sent again.
                        Some(Outcome::Lost) => {
                            let e = "the wifi connection dropped before the robot answered".to_string();
                            return Reply::Ran { label, result: Err(e) };
                        }
                        None => {}
                    }
                }
                let result = self.duckctl(t, &args, LONG).and_then(|o| {
                    if o.ok {
                        Ok(summarize(&o.stdout))
                    } else {
                        Err(diagnosis(&o))
                    }
                });
                Reply::Ran { label, result }
            }
            Job::Logs { unit } => {
                let path = std::env::temp_dir().join(format!("duck-{unit}.log"));
                let params = json!({"unit": unit, "lines": 300, "boot": 0});
                let text = match self.lane.call("system.logs", params, LANE_BUDGET) {
                    Some(Outcome::Answer(Ok(v))) => {
                        self.over_wifi = true;
                        Ok(journal_text(&v))
                    }
                    Some(Outcome::Answer(Err(e))) => Err(e),
                    _ => {
                        let args = vec!["logs".into(), unit.clone(), "-n".into(), "300".into()];
                        self.duckctl(t, &args, LONG)
                            .and_then(|o| if o.ok { Ok(o.stdout) } else { Err(diagnosis(&o)) })
                    }
                };
                let result = text.and_then(|text| {
                    std::fs::write(&path, text).map_err(|e| e.to_string())?;
                    Ok(path)
                });
                Reply::Logs { unit, result }
            }
        }
    }
}

/// `system.logs`'s lines, one per line, as `duckctl logs` prints them.
fn journal_text(result: &Value) -> String {
    let mut text = String::new();
    for line in result["lines"].as_array().into_iter().flatten() {
        match line.as_str() {
            Some(s) => text.push_str(s),
            None => text.push_str(&line.to_string()),
        }
        text.push('\n');
    }
    text
}

/// One line for a notification: the result if it is short, else that it worked.
fn summarize(stdout: &str) -> String {
    let Ok(v) = serde_json::from_str::<Value>(stdout) else {
        return stdout.lines().next_back().unwrap_or("done").to_string();
    };
    summarize_result(&v["result"])
}

fn summarize_result(result: &Value) -> String {
    match result {
        Value::Null => "done".into(),
        Value::String(s) => s.clone(),
        Value::Bool(b) => b.to_string(),
        r => {
            let s = r.to_string();
            if s.len() <= 120 { s } else { "done".into() }
        }
    }
}

/// Starts the worker. `send` is how replies get back to the UI thread.
pub fn spawn(send: impl Fn(Reply) + Send + 'static) -> Sender<(Job, Target)> {
    let (tx, rx) = channel::<(Job, Target)>();
    std::thread::spawn(move || {
        let mut worker = Worker { lane: Lane::new(), last_ble: None, over_wifi: false };
        for (job, target) in rx {
            let label = match &job {
                Job::Health => "reading health…".to_string(),
                Job::Details => "reading details…".to_string(),
                Job::Scan => "scanning…".to_string(),
                Job::Run { label, .. } => format!("{label}…"),
                Job::Logs { unit } => format!("reading {unit} logs…"),
            };
            send(Reply::Busy(Some(label)));
            // A scan only listens, so it says nothing about how the robot is reached.
            let scan = matches!(job, Job::Scan);
            let reply = worker.handle(job, &target);
            send(reply);
            if !scan {
                send(Reply::Path(worker.over_wifi.then(|| worker.lane.ip()).flatten()));
            }
            send(Reply::Busy(None));
        }
    });
    tx
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scan_listing() {
        let text = "scanning for up to 8s…\n1 robot(s) advertising the duck service:\n  9c909f28-0f88 sky-gtc — 2 service(s)\n  aa:bb duck-c51b — 192.168.1.42, 1 service(s)  ← DUCK_ROBOT\n\n1 other device(s) in range";
        let f = parse_scan(text);
        assert_eq!(f.len(), 2);
        assert_eq!(f[0].name, "sky-gtc");
        assert_eq!(f[0].address, None);
        assert_eq!(f[1].name, "duck-c51b");
        assert_eq!(f[1].address.as_deref(), Some("192.168.1.42"));
    }

    #[test]
    fn robot_not_in_range() {
        let stderr = "scanning for up to 8s…\nno robot named \"cream\" in range. These answered to the duck service: Prod-Surfphit, duck-sim, Prod-Surfphit, duck-a4cb\nA name of the form `alias [advertised]` is one robot.\n\nThe Mac saw 74 device(s)\n\nIf the robot is one of the unnamed lines, retry.";
        let e = diagnosis_in(stderr).unwrap();
        assert!(e.starts_with("no robot named \"cream\" in range"), "{e}");
        assert_eq!(answered_instead(e).unwrap(), ["Prod-Surfphit", "duck-sim", "duck-a4cb"]);
        assert_eq!(answered_instead("the robot refused the PIN"), None);
    }
}
