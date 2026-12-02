//! Owns one mihomo process. Control uses a private Unix socket, or authenticated
//! loopback TCP on Windows and for a tunnel core.
use crate::config::{self, Config, Listener, System, Target, overlaps};
use reqwest::Client;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener, UdpSocket},
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tempfile::TempDir;
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    net::TcpStream,
    process::{Child, ChildStderr, Command},
    task::JoinHandle,
    time::{sleep, timeout},
};

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

pub type Result<T> = std::result::Result<T, String>;

/// `GET /connections`: open connections and the traffic totals.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Connections {
    pub upload_total: u64,
    pub download_total: u64,
    #[serde(deserialize_with = "null_default")]
    pub connections: Vec<Connection>,
}
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Connection {
    pub id: String,
    pub metadata: Metadata,
    pub upload: u64,
    pub download: u64,
    /// Proxies and groups the connection goes through, outermost last.
    #[serde(deserialize_with = "null_default")]
    pub chains: Vec<String>,
    pub rule: String,
    pub rule_payload: String,
}
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Metadata {
    pub network: String,
    pub host: String,
    #[serde(rename = "destinationIP")]
    pub destination_ip: String,
    #[serde(deserialize_with = "port")]
    pub destination_port: Option<u16>,
    pub process: String,
    pub inbound_name: String,
}
/// A rule set as the core reports it.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RuleSetStatus {
    pub rule_count: u64,
    /// RFC 3339; `None` until the first download.
    #[serde(deserialize_with = "updated")]
    pub updated_at: Option<String>,
}
fn null_default<'de, D: serde::Deserializer<'de>, T: Deserialize<'de> + Default>(
    d: D,
) -> std::result::Result<T, D::Error> {
    Ok(Option::<T>::deserialize(d)?.unwrap_or_default())
}
/// mihomo sends ports as strings ("443"), sometimes as numbers.
fn port<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Option<u16>, D::Error> {
    Ok(match Value::deserialize(d)? {
        Value::String(s) => s.parse().ok(),
        Value::Number(n) => n.as_u64().and_then(|n| u16::try_from(n).ok()),
        _ => None,
    })
}
/// Go's zero time ("0001-01-01…") means never.
fn updated<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<Option<String>, D::Error> {
    Ok(Option::<String>::deserialize(d)?.filter(|t| !t.is_empty() && !t.starts_with("0001")))
}

/// Number of isolated check lanes (`checks-N` listeners routed to `test-N` groups).
pub const CHECK_LANES: usize = 6;

/// Outcome of one delay test run by mihomo through a proxy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delay {
    /// The response arrived (with an accepted status) after this many ms.
    Passed(u32),
    /// No response within the timeout.
    Timeout,
    /// A response arrived, but its status was not accepted.
    WrongStatus,
    /// The connection through the proxy failed.
    Failed,
}
impl Delay {
    pub fn ms(self) -> Option<u32> {
        match self {
            Self::Passed(ms) => Some(ms),
            _ => None,
        }
    }
}

/// Soft failures of one apply: listeners that could not start.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ApplyReport {
    pub listener_errors: BTreeMap<String, String>,
}

/// Cheap, cloneable access to the controller API (no process lock needed).
#[derive(Clone)]
pub struct Controller {
    http: Client,
    base: String,
}
/// mihomo's own reason (`{"message": "…"}`) when it gives one.
fn rejected(status: u16, body: &str) -> String {
    #[derive(Deserialize)]
    struct Message {
        message: String,
    }
    match serde_json::from_str::<Message>(body) {
        Ok(Message { message }) if !message.trim().is_empty() => {
            let message = message.trim().trim_end_matches('.');
            let mut chars = message.chars();
            let first = chars.next().map(|c| c.to_uppercase().to_string());
            format!("{}{}.", first.unwrap_or_default(), chars.as_str())
        }
        _ => format!(
            "Mihomo rejected the request (HTTP {status}). {}",
            body.trim()
        ),
    }
}

impl Controller {
    async fn send(&self, req: reqwest::RequestBuilder) -> Result<reqwest::Response> {
        let r = req
            .send()
            .await
            .map_err(|_| "Mihomo control socket is unavailable.".to_string())?;
        if !r.status().is_success() {
            let status = r.status().as_u16();
            return Err(rejected(status, &r.text().await.unwrap_or_default()));
        }
        Ok(r)
    }
    pub async fn version(&self) -> Result<String> {
        #[derive(Deserialize)]
        struct V {
            version: String,
        }
        let v: V = self
            .send(self.http.get(self.url("version")))
            .await?
            .json()
            .await
            .map_err(|e| e.to_string())?;
        Ok(v.version)
    }
    pub async fn select(&self, group: &str, target: Option<&Target>) -> Result<()> {
        let name = target.map(Target::wire).unwrap_or_else(|| "REJECT".into());
        self.send(
            self.http
                .put(self.url(&format!("proxies/{group}")))
                .json(&json!({ "name": name })),
        )
        .await
        .map(drop)
    }
    /// Delay test (HEAD request, redirects not followed) run by mihomo through
    /// `proxy`. `expected` is mihomo's status syntax, e.g. `204` or `200-299/301`.
    /// Mihomo answers a status mismatch with a delay and only marks its history
    /// entry with zero, so the history decides it.
    pub async fn delay(
        &self,
        proxy: &str,
        test_url: &str,
        timeout_ms: u32,
        expected: Option<&str>,
    ) -> Result<Delay> {
        #[derive(Deserialize)]
        struct D {
            delay: u32,
        }
        let timeout_s = timeout_ms.to_string();
        let mut query = vec![("url", test_url), ("timeout", timeout_s.as_str())];
        if let Some(e) = expected {
            query.push(("expected", e));
        }
        let r = self
            .http
            .get(self.url(&format!("proxies/{proxy}/delay")))
            .query(&query)
            .timeout(Duration::from_millis(timeout_ms as u64 + 2000))
            .send()
            .await
            .map_err(|_| "Mihomo control socket is unavailable.".to_string())?;
        match r.status().as_u16() {
            504 => return Ok(Delay::Timeout),
            503 => return Ok(Delay::Failed),
            200 => {}
            status => {
                return Err(rejected(status, &r.text().await.unwrap_or_default()));
            }
        }
        let d: D = r.json().await.map_err(|e| e.to_string())?;
        if expected.is_some() {
            let info = self.proxy(proxy).await?;
            let last = info["extra"][test_url]["history"]
                .as_array()
                .and_then(|h| h.last())
                .and_then(|e| e["delay"].as_u64());
            if last == Some(0) {
                return Ok(Delay::WrongStatus);
            }
        }
        Ok(Delay::Passed(d.delay.max(1)))
    }
    /// `GET /proxies/{name}` as returned by mihomo.
    async fn proxy(&self, name: &str) -> Result<Value> {
        self.send(self.http.get(self.url(&format!("proxies/{name}"))))
            .await?
            .json()
            .await
            .map_err(|e| e.to_string())
    }
    /// The member a group currently uses (`now`).
    pub async fn group_now(&self, group: &str) -> Result<Option<String>> {
        Ok(self.proxy(group).await?["now"]
            .as_str()
            .filter(|n| !n.is_empty())
            .map(str::to_owned))
    }
    /// Open connections and the traffic totals.
    pub async fn connections(&self) -> Result<Connections> {
        self.send(self.http.get(self.url("connections")))
            .await?
            .json()
            .await
            .map_err(|e| e.to_string())
    }
    /// The core's live log from `level` up; it follows until the core stops.
    pub async fn logs(&self, level: LogLevel) -> Result<LogStream> {
        let url = self.url(&format!("logs?level={}", level.as_str()));
        // The client's short timeout is for requests; a stream stays open while
        // the core runs (a day here, then the reader opens a new one).
        let response = self
            .send(self.http.get(url).timeout(Duration::from_secs(86_400)))
            .await?;
        Ok(LogStream {
            response,
            raw: Vec::new(),
        })
    }
    pub async fn close_connection(&self, id: &str) -> Result<()> {
        self.send(self.http.delete(self.url(&format!("connections/{id}"))))
            .await
            .map(drop)
    }
    pub async fn close_all(&self) -> Result<()> {
        self.send(self.http.delete(self.url("connections")))
            .await
            .map(drop)
    }
    /// Rule sets known to the core, by name.
    pub async fn rule_providers(&self) -> Result<BTreeMap<String, RuleSetStatus>> {
        #[derive(Deserialize)]
        struct Reply {
            providers: BTreeMap<String, RuleSetStatus>,
        }
        let r: Reply = self
            .send(self.http.get(self.url("providers/rules")))
            .await?
            .json()
            .await
            .map_err(|e| e.to_string())?;
        Ok(r.providers)
    }
    /// Download a rule set again now.
    pub async fn update_rule_provider(&self, name: &str) -> Result<()> {
        self.send(
            self.http
                .put(self.url(&format!("providers/rules/{name}")))
                .timeout(Duration::from_secs(60)),
        )
        .await
        .map(drop)
    }
    /// Whether the tunnel is up in the running core.
    pub async fn tun_enabled(&self) -> Result<bool> {
        let v: Value = self
            .send(self.http.get(self.url("configs")))
            .await?
            .json()
            .await
            .map_err(|e| e.to_string())?;
        Ok(v["tun"]["enable"].as_bool().unwrap_or(false))
    }
}
impl Controller {
    fn url(&self, path: &str) -> String {
        format!("{}/{path}", self.base)
    }
}

/// What keeps the core running, and how it is stopped.
enum Owner {
    /// Our child: the supervisor (closing its stdin stops the core) or, in
    /// hosts without one, the core itself.
    Child { child: Child, supervised: bool },
    /// The administrator-run supervisor of a tunnel core (see `elevation`).
    Lease(std::net::TcpStream),
}

/// What a silent core writes to stderr: only why it died (a Go panic, a fatal
/// error). The first lines are kept: they say why.
struct Stderr {
    lines: Arc<Mutex<Vec<String>>>,
    reader: JoinHandle<()>,
}
impl Stderr {
    const LINES: usize = 100;
    fn read(stderr: ChildStderr) -> Self {
        let lines = Arc::new(Mutex::new(Vec::new()));
        let kept = lines.clone();
        let reader = tokio::spawn(async move {
            let mut stderr = BufReader::new(stderr);
            let mut line = Vec::new();
            while stderr
                .read_until(b'\n', &mut line)
                .await
                .is_ok_and(|n| n > 0)
            {
                let mut kept = kept.lock().unwrap();
                if kept.len() < Self::LINES {
                    kept.push(String::from_utf8_lossy(&line).trim_end().to_owned());
                }
                line.clear();
            }
        });
        Self { lines, reader }
    }
}

pub struct Mihomo {
    owner: Owner,
    stderr: Option<Stderr>,
    started: Instant,
    #[cfg(windows)]
    _job: Option<crate::windows_job::Job>,
    _dir: TempDir,
    endpoint: Value,
    ctl: Controller,
    check_ports: Vec<u16>,
    routed_port: u16,
    check_password: String,
    applied: Option<(Config, Vec<Listener>)>,
    check_targets: Vec<Option<Target>>,
    force: bool,
    last_errors: BTreeMap<String, String>,
}

/// File name of the core executable on this platform.
pub const BINARY: &str = if cfg!(windows) {
    "mihomo.exe"
} else {
    "mihomo"
};

/// `1.19.34` from `v1.19.34`, `Mihomo Meta v1.19.34 linux …` and similar.
pub fn version_of(text: &str) -> Option<Vec<u32>> {
    let start = text.find(|c: char| c.is_ascii_digit())?;
    let v: Vec<u32> = text[start..]
        .split(|c: char| !c.is_ascii_digit() && c != '.')
        .next()?
        .split('.')
        .filter_map(|p| p.parse().ok())
        .collect();
    (v.len() >= 2).then_some(v)
}
pub fn newer(candidate: &str, current: &str) -> bool {
    matches!((version_of(candidate), version_of(current)), (Some(a), Some(b)) if a > b)
}

/// The core shipped with this build.
pub fn bundled() -> PathBuf {
    let binary = BINARY;
    let platform = match std::env::consts::OS {
        "windows" => "win32",
        "macos" => "darwin",
        other => other,
    };
    let arch = match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        other => other,
    };
    // Packages contain only their own core beside the executable. Development
    // builds use the corresponding checked-in platform directory, never a host fallback.
    let bundled = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../assets/mihomo")
        .join(platform)
        .join(arch)
        .join(binary);
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join(binary)))
        .filter(|p| p.is_file())
        .unwrap_or(bundled)
}

pub fn local_address(listen: IpAddr, port: u16) -> SocketAddr {
    let ip = match listen {
        IpAddr::V4(v) if v.is_unspecified() => Ipv4Addr::LOCALHOST.into(),
        IpAddr::V6(v) if v.is_unspecified() => Ipv6Addr::LOCALHOST.into(),
        a => a,
    };
    SocketAddr::new(ip, port)
}

/// The controller endpoint of a new core: client settings, base URL and the
/// core's configuration keys.
fn controller(
    http: reqwest::ClientBuilder,
    dir: &Path,
    tun: bool,
) -> Result<(reqwest::ClientBuilder, String, Value)> {
    // A private Unix socket where the core runs as this user. Windows has
    // none, and a socket made by a root tunnel core is closed to the user:
    // those use loopback TCP with a random bearer secret.
    #[cfg(unix)]
    if !tun {
        let socket = dir.join("control.sock");
        return Ok((
            http.unix_socket(socket.clone()),
            "http://localhost".to_owned(),
            json!({"external-controller-unix": socket}),
        ));
    }
    let _ = (dir, tun);
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map_err(|e| e.to_string())?;
    let addr = listener.local_addr().map_err(|e| e.to_string())?;
    let secret = uuid::Uuid::new_v4().to_string();
    let mut headers = reqwest::header::HeaderMap::new();
    let mut auth = reqwest::header::HeaderValue::from_str(&format!("Bearer {secret}")).unwrap();
    auth.set_sensitive(true);
    headers.insert(reqwest::header::AUTHORIZATION, auth);
    Ok((
        http.default_headers(headers),
        format!("http://{addr}"),
        json!({"external-controller": addr.to_string(), "secret": secret}),
    ))
}

impl Mihomo {
    /// Start the bundled core. `home` keeps files between runs (rule sets);
    /// the control socket and generated config live in a private temporary folder.
    ///
    /// `tun` starts it with administrator rights, which a tunnel needs: the
    /// system asks the user, and the rights end with this process.
    pub async fn start(reserved_ports: &[u16], home: &Path, tun: bool) -> Result<Self> {
        Self::launch(reserved_ports, home, &bundled(), tun).await
    }
    async fn launch(reserved_ports: &[u16], home: &Path, core: &Path, tun: bool) -> Result<Self> {
        fs::create_dir_all(home).map_err(|e| format!("Cannot create {}: {e}", home.display()))?;
        let mut builder = tempfile::Builder::new();
        builder.prefix("homeport-");
        #[cfg(unix)]
        builder.permissions(fs::Permissions::from_mode(0o700));
        // A tunnel core runs on the host as root, which does not see a
        // sandbox's /tmp; the core home has the same path for both.
        let dir = if tun {
            builder.tempdir_in(home)
        } else {
            builder.tempdir()
        }
        .map_err(|e| e.to_string())?;
        // Keep every probe socket open until all lanes have distinct ports.
        let mut probes = Vec::new();
        let mut check_ports = Vec::new();
        while check_ports.len() < CHECK_LANES + 1 {
            let probe = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map_err(|e| e.to_string())?;
            let port = probe.local_addr().map_err(|e| e.to_string())?.port();
            if !reserved_ports.contains(&port) {
                check_ports.push(port);
            }
            probes.push(probe);
        }
        drop(probes);
        let routed_port = check_ports.pop().expect("one port for the routed listener");
        let http = crate::http().no_proxy().timeout(Duration::from_secs(4));
        let (http, base, endpoint) = controller(http, dir.path(), tun)?;
        let http = http
            .build()
            .map_err(|_| "Cannot create mihomo client.".to_string())?;
        let path = dir.path().join("config.json");
        let mut initial = json!({"mode": "rule", "rules": ["MATCH,REJECT"],
            "dns": {"enable": false}, "log-level": "silent"});
        initial
            .as_object_mut()
            .unwrap()
            .extend(endpoint.as_object().unwrap().clone());
        fs::write(&path, initial.to_string()).map_err(|e| e.to_string())?;
        let args = [
            core.as_os_str(),
            "-d".as_ref(),
            home.as_os_str(),
            "-f".as_ref(),
            path.as_os_str(),
        ];
        #[cfg(windows)]
        let mut job = None;
        let mut stderr = None;
        let owner = if tun {
            // The bundled core is named, not located: see `supervisor::run`.
            let beside = crate::supervisor::executable().and_then(|exe| exe.parent());
            let mut args = args.map(std::ffi::OsString::from).to_vec();
            if let (true, Some(name)) = (core.parent() == beside, core.file_name()) {
                args[0] = name.into();
            }
            Owner::Lease(crate::elevation::start(&args, dir.path()).await?)
        } else {
            let supervisor = crate::supervisor::executable();
            let supervised = supervisor.is_some();
            let mut cmd = Command::new(supervisor.map_or(core, |exe| exe.as_path()));
            if supervised {
                cmd.arg(crate::supervisor::ARG);
                cmd.args(args);
            } else {
                cmd.args(&args[1..]);
            }
            cmd.stdin(if supervised {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .kill_on_drop(!supervised);
            for (key, value) in crate::supervisor::GO_ENV {
                if std::env::var_os(key).is_none() {
                    cmd.env(key, value);
                }
            }
            // HOMEPORT_MIHOMO_LOG=debug|info|warning shows the core's log on stderr.
            if config::log_level() == "silent" {
                cmd.stdout(Stdio::null()).stderr(Stdio::piped());
            } else {
                cmd.stdout(Stdio::inherit()).stderr(Stdio::inherit());
            }
            // The kernel stops the core if the application crashes or is killed.
            #[cfg(target_os = "linux")]
            if !supervised {
                let parent = std::process::id();
                unsafe {
                    cmd.pre_exec(move || {
                        if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
                            return Err(std::io::Error::last_os_error());
                        }
                        if libc::getppid() as u32 != parent {
                            return Err(std::io::Error::other("Parent exited"));
                        }
                        Ok(())
                    });
                }
            }
            #[cfg(windows)]
            cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW
            let mut child = cmd
                .spawn()
                .map_err(|e| format!("Cannot start mihomo: {e}"))?;
            stderr = child.stderr.take().map(Stderr::read);
            #[cfg(windows)]
            if !supervised {
                let pid = child.id().ok_or("Mihomo exited before job assignment")?;
                job = Some(crate::windows_job::Job::attach(pid).map_err(|e| e.to_string())?);
            }
            Owner::Child { child, supervised }
        };
        let mut core = Self {
            owner,
            stderr,
            started: Instant::now(),
            #[cfg(windows)]
            _job: job,
            _dir: dir,
            endpoint,
            ctl: Controller { http, base },
            check_ports,
            routed_port,
            check_password: format!("{:016x}{:016x}", rand(), rand()),
            applied: None,
            check_targets: vec![None; CHECK_LANES],
            force: false,
            last_errors: BTreeMap::new(),
        };
        for _ in 0..150 {
            if !core.alive() {
                return Err("Mihomo exited during startup.".into());
            }
            if core.version().await.is_ok() {
                return Ok(core);
            }
            sleep(Duration::from_millis(40)).await;
        }
        Err("Mihomo controller did not become ready.".into())
    }
    pub fn alive(&mut self) -> bool {
        match &mut self.owner {
            Owner::Child { child, .. } => matches!(child.try_wait(), Ok(None)),
            // The supervisor never writes: anything but "nothing yet" is its exit.
            Owner::Lease(lease) => {
                use std::io::Read;
                matches!(lease.read(&mut [0]), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock)
            }
        }
    }
    /// How long the process has run.
    pub fn uptime(&self) -> Duration {
        self.started.elapsed()
    }
    /// What the core wrote to stderr before it stopped (empty when nothing or
    /// not captured). Call after [`alive`](Self::alive) turned false.
    pub async fn output(&mut self) -> String {
        let Some(out) = &mut self.stderr else {
            return String::new();
        };
        // The pipe closes with the process; let the reader take the rest
        // (once: a finished reader must not be polled again).
        if !out.reader.is_finished() {
            let _ = timeout(Duration::from_secs(1), &mut out.reader).await;
        }
        out.lines.lock().unwrap().join("\n")
    }
    /// Runs with administrator rights (started with `tun`).
    pub fn elevated(&self) -> bool {
        matches!(self.owner, Owner::Lease(_))
    }
    pub async fn stop(&mut self) {
        match &mut self.owner {
            Owner::Child { child, supervised } => {
                if *supervised {
                    // Never kill the guard first: closing the pipe asks it to kill+reap.
                    drop(child.stdin.take());
                } else {
                    let _ = child.start_kill();
                }
                let _ = child.wait().await;
            }
            Owner::Lease(lease) => {
                // Windows has no SIGTERM: let mihomo undo the tunnel while it
                // lives. Then close the lease; the supervisor closes its end
                // once the core is reaped.
                let off = self.ctl.http.patch(self.ctl.url("configs"));
                let off = off.json(&json!({"tun": {"enable": false}}));
                let _ = self.ctl.send(off).await;
                let _ = lease.shutdown(std::net::Shutdown::Write);
                for _ in 0..250 {
                    if !self.alive() {
                        break;
                    }
                    sleep(Duration::from_millis(40)).await;
                }
            }
        }
    }
    pub fn check_ports(&self) -> &[u16] {
        &self.check_ports
    }
    pub fn applied(&self) -> Option<&Config> {
        self.applied
            .as_ref()
            .filter(|_| !self.force)
            .map(|(c, _)| c)
    }
    /// Re-send the full configuration on the next apply (retries failed listeners).
    pub fn force_next(&mut self) {
        self.force = true;
    }

    // ---- controller -------------------------------------------------------
    pub fn controller(&self) -> Controller {
        self.ctl.clone()
    }
    pub async fn version(&self) -> Result<String> {
        self.ctl.version().await
    }
    pub async fn select(&self, group: &str, target: Option<&Target>) -> Result<()> {
        self.ctl.select(group, target).await
    }

    /// HTTP client that exits through the isolated check lane `lane`.
    pub fn check_client(&self, lane: usize) -> Result<Client> {
        let port = *self
            .check_ports
            .get(lane)
            .ok_or_else(|| "Unknown check lane.".to_string())?;
        let proxy = reqwest::Proxy::all(format!("socks5h://127.0.0.1:{port}"))
            .map_err(|_| "Invalid test listener.".to_string())?
            .basic_auth(crate::socks::USER, &self.check_password);
        crate::http()
            .no_proxy()
            .proxy(proxy)
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(5))
            .build()
            .map_err(|_| "Cannot create test client.".to_string())
    }
    /// HTTP client whose traffic follows the ordinary rules (like the user's).
    pub fn routed_client(&self) -> Result<Client> {
        let proxy = reqwest::Proxy::all(format!("socks5h://127.0.0.1:{}", self.routed_port))
            .map_err(|_| "Invalid routed listener.".to_string())?
            .basic_auth(crate::socks::USER, &self.check_password);
        crate::http()
            .no_proxy()
            .proxy(proxy)
            .connect_timeout(Duration::from_secs(20))
            .build()
            .map_err(|_| "Cannot create routed client.".to_string())
    }
    /// The routed listener, to open raw TCP connections through it.
    pub fn routed_socks(&self) -> crate::socks::Socks {
        crate::socks::Socks {
            port: self.routed_port,
            password: self.check_password.clone(),
        }
    }
    pub async fn route_checks(&mut self, lane: usize, target: Option<Target>) -> Result<()> {
        if lane >= self.check_targets.len() {
            return Err("Unknown check lane.".into());
        }
        self.select(&format!("test-{lane}"), target.as_ref())
            .await?;
        self.check_targets[lane] = target;
        Ok(())
    }

    // ---- configuration ----------------------------------------------------
    /// Apply `cfg`. Optional listeners that cannot bind are reported and left out.
    /// After a failure the next apply re-sends everything (the core may be half-updated).
    pub async fn apply(&mut self, cfg: &Config) -> Result<ApplyReport> {
        let r = self.apply_inner(cfg).await;
        match &r {
            Ok(report) => self.last_errors = report.listener_errors.clone(),
            Err(_) => self.force = true,
        }
        r
    }
    async fn apply_inner(&mut self, cfg: &Config) -> Result<ApplyReport> {
        let force = std::mem::take(&mut self.force);
        if let Some((old, _)) = self.applied.as_ref().filter(|_| !force)
            && old.same_structure(cfg)
        {
            for g in &cfg.groups {
                let before = old
                    .groups
                    .iter()
                    .find(|o| o.name == g.name)
                    .map(|o| &o.selected);
                if g.kind == config::GroupKind::Select && before != Some(&g.selected) {
                    self.select(&g.name, g.selected.as_ref()).await?;
                }
            }
            let listeners = self.applied.as_ref().unwrap().1.clone();
            let mut report = ApplyReport::default();
            for l in cfg
                .listeners
                .iter()
                .filter(|l| !listeners.iter().any(|a| a.name == l.name))
            {
                let e = self
                    .last_errors
                    .get(&l.name)
                    .cloned()
                    .unwrap_or_else(|| "Listener is not running.".into());
                report.listener_errors.insert(l.name.clone(), e);
            }
            self.retire_changed_routes(cfg).await?;
            self.applied = Some((cfg.clone(), listeners));
            return Ok(report);
        }
        let previous: Vec<Listener> = self
            .applied
            .as_ref()
            .map(|(_, l)| l.clone())
            .unwrap_or_default();
        // Optional listeners may fail softly at startup or when they were already
        // configured (and failing) before; a newly requested listener must work.
        let known = |l: &Listener| {
            self.applied
                .as_ref()
                .is_none_or(|(c, _)| c.listeners.contains(l))
        };
        let mut report = ApplyReport::default();
        let mut active: Vec<Listener> = Vec::new();
        for l in &cfg.listeners {
            let ours = previous
                .iter()
                .any(|p| p.listen == l.listen && p.port == l.port);
            if ours {
                active.push(l.clone());
                continue;
            }
            let addr = SocketAddr::new(l.listen, l.port);
            let free = !self.check_ports.contains(&l.port)
                && l.port != self.routed_port
                && TcpListener::bind(addr).is_ok()
                && UdpSocket::bind(addr).is_ok();
            // A wildcard and a specific address on the same port collide with our own old socket.
            let ours_overlap = previous
                .iter()
                .any(|p| p.port == l.port && overlaps(p.listen, l.listen));
            if free || ours_overlap {
                active.push(l.clone());
            } else if l.optional && known(l) {
                report.listener_errors.insert(
                    l.name.clone(),
                    format!("Cannot listen on {addr}. Check the address and port."),
                );
            } else {
                return Err(format!(
                    "Cannot listen on {addr}. Check the address and port."
                ));
            }
        }
        // Release overlapping old sockets before binding replacements.
        let overlapping: Vec<&Listener> = active
            .iter()
            .filter(|l| {
                previous.iter().any(|p| {
                    p.port == l.port && p.listen != l.listen && overlaps(p.listen, l.listen)
                })
            })
            .collect();
        if !overlapping.is_empty() {
            let interim: Vec<&Listener> = active
                .iter()
                .filter(|l| !overlapping.iter().any(|o| o.name == l.name))
                .collect();
            self.put_config(cfg, &interim).await?;
        }
        let refs: Vec<&Listener> = active.iter().collect();
        self.put_config(cfg, &refs).await?;
        // Handshake every listener; drop optional ones that do not answer.
        let mut failed = Vec::new();
        for l in &active {
            if let Err(e) = handshake(l).await {
                if l.optional && known(l) {
                    failed.push(l.name.clone());
                    report.listener_errors.insert(l.name.clone(), e);
                } else {
                    return Err(e);
                }
            }
        }
        if !failed.is_empty() {
            active.retain(|l| !failed.contains(&l.name));
            let refs: Vec<&Listener> = active.iter().collect();
            self.put_config(cfg, &refs).await?;
        }
        self.retire_changed_routes(cfg).await?;
        self.applied = Some((cfg.clone(), active));
        Ok(report)
    }
    /// Established TCP streams and UDP associations keep their original
    /// outbound across a reload. Retire affected routes before acknowledging
    /// the change, leaving listeners with independent rules alone.
    async fn retire_changed_routes(&self, cfg: &Config) -> Result<()> {
        let Some((old, _)) = &self.applied else {
            return Ok(());
        };
        let changed = changed_outbounds(old, cfg);
        if changed.is_empty() && old.rules == cfg.rules && old.listener_rules == cfg.listener_rules
        {
            return Ok(());
        }
        for conn in self.ctl.connections().await?.connections {
            let inbound = &conn.metadata.inbound_name;
            let rules_changed = !inbound.starts_with("checks-")
                && rules_for(old, inbound) != rules_for(cfg, inbound);
            if rules_changed
                || conn
                    .chains
                    .iter()
                    .any(|name| changed.contains(name.as_str()))
            {
                self.ctl.close_connection(&conn.id).await?;
            }
        }
        Ok(())
    }
    async fn put_config(&self, cfg: &Config, listeners: &[&Listener]) -> Result<()> {
        let doc = config::render(
            cfg,
            &System {
                controller: &self.endpoint,
                check_ports: &self.check_ports,
                check_password: &self.check_password,
                check_targets: &self.check_targets,
                routed_port: Some(self.routed_port),
            },
            listeners,
        );
        self.ctl
            .send(
                self.ctl
                    .http
                    .put(self.ctl.url("configs?force=false"))
                    .json(&json!({"payload": doc.to_string()})),
            )
            .await?;
        if cfg.tun.is_some() && !self.ctl.tun_enabled().await? {
            return Err(
                "The tunnel could not start after authorization. Check the core log and try again."
                    .into(),
            );
        }
        // A reload can keep an old selection by name; acknowledge every select group explicitly.
        for g in &cfg.groups {
            if g.kind == config::GroupKind::Select {
                self.select(&g.name, g.selected.as_ref()).await?;
            }
        }
        Ok(())
    }
}

fn rules_for<'a>(cfg: &'a Config, inbound: &str) -> &'a [config::Rule] {
    cfg.listener_rules
        .iter()
        .find(|(name, _)| name == inbound)
        .map_or(&cfg.rules, |(_, rules)| rules)
}

/// The controller lists outbound names for open connections. A dialer can
/// itself be a group or another proxy, so propagate changes up the old route.
fn changed_outbounds<'a>(old: &'a Config, new: &Config) -> HashSet<&'a str> {
    let proxies: HashMap<_, _> = new.proxies.iter().map(|p| (&p.name, p)).collect();
    let groups: HashMap<_, _> = new.groups.iter().map(|g| (&g.name, g)).collect();
    let mut changed = HashSet::new();
    let mut parents: HashMap<&str, Vec<&str>> = HashMap::new();
    let mut depends = |parent: &'a str, target: &'a Target| {
        if let Target::Proxy(name) | Target::Group(name) = target {
            parents.entry(name.as_str()).or_default().push(parent);
        }
    };
    for p in &old.proxies {
        if proxies.get(&p.name).copied() != Some(p) {
            changed.insert(p.name.as_str());
        }
        if let Some(target) = &p.dialer {
            depends(&p.name, target);
        }
    }
    for g in &old.groups {
        let select = g.kind == config::GroupKind::Select;
        if groups.get(&g.name).is_none_or(|next| {
            g.kind != next.kind
                || g.selected != next.selected
                || (!select && g.members != next.members)
        }) {
            changed.insert(g.name.as_str());
        }
        if select {
            if let Some(t) = &g.selected {
                depends(&g.name, t);
            }
        } else {
            for t in &g.members {
                depends(&g.name, t);
            }
        }
    }
    let mut pending: Vec<_> = changed.iter().copied().collect();
    while let Some(name) = pending.pop() {
        for parent in parents.remove(name).unwrap_or_default() {
            if changed.insert(parent) {
                pending.push(parent);
            }
        }
    }
    changed
}

async fn handshake(l: &Listener) -> Result<()> {
    let addr = local_address(l.listen, l.port);
    let socks = matches!(
        l.kind,
        config::ListenerKind::Mixed | config::ListenerKind::Socks
    );
    timeout(Duration::from_secs(2), async {
        let mut stream = TcpStream::connect(addr).await?;
        if !socks {
            // Nothing to say without a client: an accepted connection is enough.
            return Ok(());
        }
        let method = if l.users.is_empty() { 0 } else { 2 };
        if !crate::socks::greet(&mut stream, method).await? {
            return Err(std::io::Error::other(
                "SOCKS authentication method mismatch",
            ));
        }
        Ok(())
    })
    .await
    .map_err(|_| format!("Listener {addr} timed out."))?
    .map_err(|_| format!("Listener {addr} failed its SOCKS handshake."))
}

fn rand() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos(),
    );
    h.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn versions_compare_numerically() {
        assert_eq!(
            version_of("Mihomo Meta v1.19.32 linux amd64"),
            Some(vec![1, 19, 32])
        );
        assert!(newer("1.19.34", "v1.19.32"));
        assert!(newer("1.20.0", "1.19.99"));
        assert!(!newer("1.19.32", "Mihomo Meta v1.19.32"));
        assert!(!newer("garbage", "1.19.32"));
    }
}

/// How serious a line of the core's log is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LogLevel {
    Debug,
    Info,
    Warning,
    #[serde(alias = "fatal")]
    Error,
}
impl LogLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Debug => "debug",
            Self::Info => "info",
            Self::Warning => "warning",
            Self::Error => "error",
        }
    }
}
/// One line of the core's log.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct LogLine {
    #[serde(rename = "type")]
    pub level: LogLevel,
    pub payload: String,
}
/// The core's live log ([`Controller::logs`]).
pub struct LogStream {
    response: reqwest::Response,
    /// Bytes of the line not yet complete: a character may span two chunks.
    raw: Vec<u8>,
}
impl LogStream {
    /// The next line; `None` once the core stops. Cancel-safe: nothing read is lost.
    pub async fn next(&mut self) -> Option<LogLine> {
        loop {
            while let Some(end) = self.raw.iter().position(|b| *b == b'\n') {
                let line: Vec<u8> = self.raw.drain(..=end).collect();
                if let Ok(line) = serde_json::from_slice(&line) {
                    return Some(line);
                }
            }
            let chunk = self.response.chunk().await.ok()??;
            self.raw.extend_from_slice(&chunk);
        }
    }
}
