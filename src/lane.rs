//! The wifi lane: the robot's own JSON-RPC, over its network instead of Bluetooth.
//!
//! A robot in secure mode also answers on its gateway's port 9444: the setup code's Noise
//! handshake (`duck-auth`), then one JSON-RPC line per call into a `btd` session, with the same
//! rules as the radio (`btd/src/lane.rs` on the robot, `src-tauri/src/wifi_lane.rs` in the phone
//! app). A call is milliseconds instead of a five-second scan and connect, and it leaves the
//! robot's Bluetooth alone, which does not take back-to-back connections well.
//!
//! **An optimisation, never a dependency.** [`Lane::call`] answers `None` whenever it cannot
//! carry a call — no address known, no setup code held, the port refuses, the lane closed — and
//! the worker runs duckctl over Bluetooth as before. A failed open is not retried for
//! [`RETRY_AFTER`], so a robot without the lane, or on another network, costs one refused
//! connect a minute.
//!
//! The setup code is the one `duckctl setup-code add` stored: this file is read, never written.

use serde_json::{json, Value};
use std::io::{BufRead, BufReader};
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, DuplexStream, Lines, ReadHalf, WriteHalf};
use tokio::net::TcpStream;

/// `duck-gateway`'s second door.
const PORT: u16 = 9444;
const CONNECT: Duration = Duration::from_secs(3);
const HANDSHAKE: Duration = Duration::from_secs(5);
/// After a failed open, Bluetooth only, for this long.
const RETRY_AFTER: Duration = Duration::from_secs(60);
/// The robot closes a lane after 60 s without a request; reopening is cheaper than keeping it.
const IDLE: Duration = Duration::from_secs(50);
const PIPE: usize = 256 * 1024;

/// What a robot's setup code proves: its first name, which the handshake binds, and its key.
#[derive(Clone, Debug, PartialEq)]
pub struct Credential {
    pub id: String,
    pub key: [u8; 32],
}

/// duckctl's setup-codes file: `$XDG_CONFIG_HOME/duckctl/setup-codes`, else `~/.config/…`.
fn codes_path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|h| h.join(".config")))?;
    Some(base.join("duckctl").join("setup-codes"))
}

/// `md1:<first name>:<64 hex>`, possibly with the label serial in front.
fn parse_code(text: &str) -> Option<Credential> {
    let code = &text[text.find("md1:")?..];
    let mut fields = code.trim().split(':').skip(1);
    let (Some(id), Some(hex), None) = (fields.next(), fields.next(), fields.next()) else { return None };
    if id.is_empty() || hex.len() != 64 || !hex.is_ascii() {
        return None;
    }
    let mut key = [0u8; 32];
    for (i, b) in key.iter_mut().enumerate() {
        *b = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(Credential { id: id.to_string(), key })
}

/// The code filed under `name`, the way duckctl matches `--name`: `alias [advertised]` answers
/// to either half.
fn lookup(contents: &str, name: &str) -> Option<Credential> {
    contents.lines().find_map(|line| {
        let (filed, code) = line.trim().split_once(' ')?;
        let answers = filed == name
            || filed.strip_suffix(']').and_then(|s| s.rsplit_once(" [")).is_some_and(|(a, b)| a == name || b == name);
        if answers { parse_code(code) } else { None }
    })
}

pub fn credential(name: &str) -> Option<Credential> {
    let file = std::fs::File::open(codes_path()?).ok()?;
    let mut contents = String::new();
    for line in BufReader::new(file).lines().map_while(Result::ok) {
        contents.push_str(&line);
        contents.push('\n');
    }
    lookup(&contents, name)
}

struct Open {
    write: WriteHalf<DuplexStream>,
    lines: Lines<tokio::io::BufReader<ReadHalf<DuplexStream>>>,
    last_used: Instant,
}

/// One robot's lane, owned by the worker thread.
pub struct Lane {
    rt: tokio::runtime::Runtime,
    robot: Option<String>,
    ip: Option<IpAddr>,
    open: Option<Open>,
    retry_after: Option<Instant>,
    next_id: u64,
    /// Why the lane last stood aside, for the log.
    why_not: String,
}

pub enum Outcome {
    /// The robot answered: its `result`, or its error message.
    Answer(Result<Value, String>),
    /// The call was sent and the lane went away before the answer. Asking again over Bluetooth
    /// is harmless for a read, not for an action.
    Lost,
}

impl Lane {
    pub fn new() -> Self {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("tokio runtime");
        Self { rt, robot: None, ip: None, open: None, retry_after: None, next_id: 1, why_not: String::new() }
    }

    /// Another robot, or none: forget everything about the last one.
    pub fn set_robot(&mut self, robot: Option<&str>) {
        if self.robot.as_deref() != robot {
            self.robot = robot.map(String::from);
            self.ip = None;
            self.open = None;
            self.retry_after = None;
        }
    }

    pub fn ip(&self) -> Option<IpAddr> {
        self.ip
    }

    /// The robot's address, from its advertisement or a `net.status`. A new address is a new
    /// path, worth trying at once.
    pub fn learn_ip(&mut self, ip: Option<IpAddr>) {
        if ip.is_some() && ip != self.ip {
            self.ip = ip;
            self.open = None;
            self.retry_after = None;
        }
    }

    /// Whether a call could go over wifi now, before an address is looked for.
    pub fn possible(&self) -> bool {
        self.robot.as_deref().and_then(credential).is_some() && self.retry_after.is_none_or(|t| Instant::now() >= t)
    }

    /// Carry one call, or `None` for "use Bluetooth". Written to the app's log either way, once
    /// the lane was tried.
    pub fn call(&mut self, method: &str, params: Value, budget: Duration) -> Option<Outcome> {
        let start = Instant::now();
        let tried = self.robot.is_some() && self.ip.is_some();
        let outcome = self.call_inner(method, params, budget);
        if tried {
            let (status, text) = match &outcome {
                Some(Outcome::Answer(Ok(v))) => ("answered".to_string(), v.to_string()),
                Some(Outcome::Answer(Err(e))) => ("robot returned an error".to_string(), e.clone()),
                Some(Outcome::Lost) => ("lane dropped before the answer".to_string(), String::new()),
                None => ("no lane: Bluetooth instead".to_string(), std::mem::take(&mut self.why_not)),
            };
            let ip = self.ip.map(|i| i.to_string()).unwrap_or_default();
            crate::duck::log_call(&[format!("[wifi {ip}]"), method.to_string()], start.elapsed(), Some(status), &text, "");
        }
        outcome
    }

    fn call_inner(&mut self, method: &str, params: Value, budget: Duration) -> Option<Outcome> {
        let robot = self.robot.clone()?;
        let ip = self.ip?;
        if self.retry_after.is_some_and(|t| Instant::now() < t) {
            self.why_not = "a recent attempt failed; trying again in a minute".into();
            return None;
        }
        let Some(cred) = credential(&robot) else {
            self.why_not = format!("no setup code held for {robot} (duckctl setup-code add)");
            return None;
        };
        if self.open.as_ref().is_some_and(|o| o.last_used.elapsed() > IDLE) {
            self.open = None;
        }
        if self.open.is_none() {
            match self.rt.block_on(connect(ip, &cred)) {
                Ok(open) => self.open = Some(open),
                Err(why) => {
                    // "No route to host" from an app is macOS's Local Network privacy refusing it,
                    // typically while its permission prompt is still on screen: try again soon.
                    let wait = if why.contains("os error 65") { Duration::from_secs(10) } else { RETRY_AFTER };
                    if why.contains("os error 65") {
                        self.why_not = format!("{why}: allow Microduck under System Settings → Privacy & Security → Local Network");
                    } else {
                        self.why_not = why;
                    }
                    self.retry_after = Some(Instant::now() + wait);
                    return None;
                }
            }
        }
        let id = self.next_id;
        self.next_id += 1;
        let mut line = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}).to_string();
        line.push('\n');
        let open = self.open.as_mut()?;
        open.last_used = Instant::now();
        let reply = self.rt.block_on(async {
            open.write.write_all(line.as_bytes()).await.map_err(|_| false)?;
            let read = async {
                // Notifications carry no id; replies to anything else are not ours.
                while let Ok(Some(line)) = open.lines.next_line().await {
                    if let Ok(v) = serde_json::from_str::<Value>(&line) {
                        if v.get("id").and_then(Value::as_u64) == Some(id) {
                            return Some(v);
                        }
                    }
                }
                None
            };
            match tokio::time::timeout(budget, read).await {
                Ok(Some(v)) => Ok(v),
                Ok(None) => Err(true),
                Err(_) => Err(true),
            }
        });
        match reply {
            Ok(v) => {
                if let Some(msg) = v["error"]["message"].as_str() {
                    return Some(Outcome::Answer(Err(msg.to_string())));
                }
                Some(Outcome::Answer(Ok(v["result"].clone())))
            }
            // Not even written: nothing reached the robot.
            Err(false) => {
                self.open = None;
                self.retry_after = Some(Instant::now() + RETRY_AFTER);
                None
            }
            Err(true) => {
                self.open = None;
                self.retry_after = Some(Instant::now() + RETRY_AFTER);
                Some(Outcome::Lost)
            }
        }
    }
}

async fn connect(ip: IpAddr, cred: &Credential) -> Result<Open, String> {
    let mut remote = tokio::time::timeout(CONNECT, TcpStream::connect(SocketAddr::new(ip, PORT)))
        .await
        .map_err(|_| "connect timed out".to_string())?
        .map_err(|e| e.to_string())?;
    let session = tokio::time::timeout(HANDSHAKE, duck_auth::tcp::app_handshake(&mut remote, &cred.key, &cred.id))
        .await
        .map_err(|_| "handshake timed out".to_string())?
        .map_err(|_| "handshake refused".to_string())?;
    // The Noise records stay on the far side of a local pipe; this end reads and writes lines.
    let (ours, theirs) = tokio::io::duplex(PIPE);
    tokio::spawn(async move {
        let _ = duck_auth::tcp::proxy(theirs, remote, session).await;
    });
    let (read, write) = tokio::io::split(ours);
    Ok(Open { write, lines: tokio::io::BufReader::new(read).lines(), last_used: Instant::now() })
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";

    #[test]
    fn finds_a_code_by_name() {
        let file = format!("duck-04cb md1:duck-04cb:{KEY}\nProd-Surfphit md1:duck-04cb:{KEY}\nbroken line\n");
        let c = lookup(&file, "Prod-Surfphit").unwrap();
        assert_eq!(c.id, "duck-04cb");
        assert_eq!(c.key[1], 0x11);
        assert!(lookup(&file, "cream").is_none());
        assert_eq!(parse_code(&format!("SN123:md1:duck-1:{KEY}")).unwrap().id, "duck-1");
        assert!(parse_code("md1:duck-1:abc").is_none());
    }

    /// Nothing known, nothing tried: no address or no code means Bluetooth, without a connect.
    #[test]
    fn stands_aside_without_an_address() {
        let mut lane = Lane::new();
        lane.set_robot(Some("no-such-robot-here"));
        assert!(lane.call("robot.health", json!({}), Duration::from_secs(1)).is_none());
        lane.learn_ip(Some("127.0.0.1".parse().unwrap()));
        assert!(lane.call("robot.health", json!({}), Duration::from_secs(1)).is_none());
    }

    /// Against a real robot on this network:
    /// `DUCK_LANE_ROBOT=Prod-Surfphit DUCK_LANE_IP=192.168.10.127 cargo test real_robot -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn real_robot() {
        let mut lane = Lane::new();
        lane.set_robot(Some(&std::env::var("DUCK_LANE_ROBOT").unwrap()));
        lane.learn_ip(Some(std::env::var("DUCK_LANE_IP").unwrap().parse().unwrap()));
        for (method, params) in [
            ("robot.health", json!({})),
            ("system.info", json!({})),
            ("hello", json!({"api_version": 72, "client": "microduck-companion"})),
            ("net.status", json!({})),
            ("robot.skills", json!({})),
        ] {
            let t = Instant::now();
            match lane.call(method, params, Duration::from_secs(10)) {
                Some(Outcome::Answer(r)) => println!("{method} ({:?}): {}", t.elapsed(), match r {
                    Ok(v) => v.to_string().chars().take(300).collect::<String>(),
                    Err(e) => format!("error: {e}"),
                }),
                Some(Outcome::Lost) => panic!("{method}: lane lost"),
                None => panic!("{method}: no lane"),
            }
        }
    }
}
