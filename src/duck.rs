//! Everything that talks to the robot goes through `duckctl`, one command at a time.
//!
//! One duckctl command is one Bluetooth connection — scan, connect, prove the PIN, ask,
//! disconnect — so there is exactly one worker thread and a queue in front of it. Two commands
//! never race for the radio, and nothing here ever loops on the robot.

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
}

#[derive(Debug)]
pub enum Job {
    Health,
    /// Name, release, wifi and skills: what changes rarely, so it is read once and on request.
    Details,
    /// Advertisements only: the robot is not connected to.
    Scan,
    Run { label: String, args: Vec<String> },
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
}

/// Where duckctl usually lives. A GUI app's PATH is launchd's, which has none of these.
fn search_dirs() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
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
    match status {
        None => Err(format!("duckctl gave no answer in {}s", limit.as_secs())),
        Some(s) => Ok(Output { ok: s.success(), stdout, stderr }),
    }
}

/// The last thing duckctl said on stderr is its diagnosis; progress lines start with `·`.
fn diagnosis(out: &Output) -> String {
    if let Ok(v) = serde_json::from_str::<Value>(&out.stdout) {
        if let Some(msg) = v["error"]["message"].as_str() {
            return msg.to_string();
        }
    }
    out.stderr
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('·') && !l.starts_with("scanning") && !l.starts_with("connecting"))
        .next_back()
        .unwrap_or("duckctl failed")
        .to_string()
}

/// A JSON-RPC reply's `result`.
fn call(t: &Target, args: &[&str], limit: Duration) -> Result<Value, String> {
    let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
    let out = run(t, &args, limit)?;
    if !out.ok {
        return Err(diagnosis(&out));
    }
    let v: Value = serde_json::from_str(&out.stdout).map_err(|_| diagnosis(&out))?;
    if v.get("error").is_some() {
        return Err(diagnosis(&out));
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

fn handle(job: Job, t: &Target) -> Reply {
    match job {
        Job::Health => {
            // Bluetooth on a Mac drops the odd first connection; one quiet retry, never more.
            let mut r = call(t, &["health"], SHORT);
            if r.is_err() {
                std::thread::sleep(Duration::from_secs(3));
                r = call(t, &["health"], SHORT);
            }
            Reply::Health(r)
        }
        Job::Details => {
            let mut error = None;
            let mut get = |args: &[&str]| match call(t, args, SHORT) {
                Ok(v) => Some(v),
                Err(e) => {
                    error.get_or_insert(e);
                    None
                }
            };
            let info = get(&["info"]);
            let version = get(&["version"]);
            let wifi = get(&["wifi", "status"]);
            let skills = get(&["policy", "skills"]).map(|v| skill_names(&v));
            Reply::Details { info, version, wifi, skills, error }
        }
        Job::Scan => {
            // `scan` takes no --name, and lists every robot whatever DUCK_ROBOT says.
            let bare = Target { robot: None, ..t.clone() };
            Reply::Scan(run(&bare, &["scan".into()], SHORT).map(|o| parse_scan(&format!("{}\n{}", o.stdout, o.stderr))))
        }
        Job::Run { label, args } => {
            let result = run(t, &args, LONG).and_then(|o| {
                if o.ok {
                    Ok(summarize(&o.stdout))
                } else {
                    Err(diagnosis(&o))
                }
            });
            Reply::Ran { label, result }
        }
        Job::Logs { unit } => {
            let args = vec!["logs".into(), unit.clone(), "-n".into(), "300".into()];
            let result = run(t, &args, LONG).and_then(|o| {
                if !o.ok {
                    return Err(diagnosis(&o));
                }
                let path = std::env::temp_dir().join(format!("duck-{unit}.log"));
                std::fs::write(&path, o.stdout).map_err(|e| e.to_string())?;
                Ok(path)
            });
            Reply::Logs { unit, result }
        }
    }
}

/// One line for a notification: the result if it is short, else that it worked.
fn summarize(stdout: &str) -> String {
    let Ok(v) = serde_json::from_str::<Value>(stdout) else {
        return stdout.lines().next_back().unwrap_or("done").to_string();
    };
    match &v["result"] {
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
        for (job, target) in rx {
            let label = match &job {
                Job::Health => "reading health…".to_string(),
                Job::Details => "reading details…".to_string(),
                Job::Scan => "scanning…".to_string(),
                Job::Run { label, .. } => format!("{label}…"),
                Job::Logs { unit } => format!("reading {unit} logs…"),
            };
            send(Reply::Busy(Some(label)));
            let reply = handle(job, &target);
            send(reply);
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
}
