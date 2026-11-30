//! The work on a server over SSH ([`crate::ssh`]). Connecting signs in with
//! the password (or the user's key from `~/.ssh`) and lets homeport's own key
//! in (`authorized_keys`); every later action signs in with that key.
//! Installing uploads the Compose stack, runs `install.sh` as root and writes
//! the panel file; the image's server preset (presets/server.sql) configures
//! the new homeport. Cleaning up runs `uninstall.sh` the same way and takes
//! the key out again.
use crate::{
    ACTIVITY, Health, LOG, Load, Release, SERVERS, SUDO, Server, Status,
    registry::published,
    ssh::{Auth, KEY_REFUSED, Output, Ssh, Sudo, err, key, public_line, quote, user_keys},
};
use homeport_kernel::prelude::*;
use std::{net::IpAddr, time::Duration};

/// The panel's address and sign-in, in the home folder of the SSH login.
/// Any homeport that connects to the server reads it.
pub const PANEL_FILE: &str = "homeport-panel.txt";

/// The SSH access the user enters to connect a server.
#[derive(Clone, Debug, PartialEq)]
pub struct Access {
    pub host: String,
    pub ssh_port: u16,
    pub login: String,
    /// Empty: sign in with homeport's key (a server connected before) or
    /// the user's own key from `~/.ssh`.
    pub password: String,
}
impl Default for Access {
    fn default() -> Self {
        Self {
            host: String::new(),
            ssh_port: 22,
            login: "root".into(),
            password: String::new(),
        }
    }
}
impl Access {
    pub fn problem(&self) -> Option<&'static str> {
        Some(if self.host.trim().is_empty() {
            "Enter the server address."
        } else if self.login.trim().is_empty() {
            "Enter the SSH login."
        } else if self.password.contains(['\n', '\r']) {
            "The SSH password cannot contain line breaks."
        } else if self.ssh_port == 0 {
            "Enter the SSH port."
        } else {
            return None;
        })
    }
    pub fn secrets(&self) -> [String; 1] {
        [self.password.clone()]
    }
}

/// How homeport is installed. Everything has a working default.
#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub panel_login: String,
    /// Empty: the current one, or a random one for a new installation.
    pub panel_password: String,
    pub disable_ipv6: bool,
    /// Empty: `<server address>.sslip.io`, which needs no DNS setup.
    pub domain: String,
    pub https_port: u16,
    /// `~/…` is in the home folder of the SSH login.
    pub directory: String,
    pub image: String,
    /// Optional Let's Encrypt contact.
    pub email: String,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            panel_login: "admin".into(),
            panel_password: String::new(),
            disable_ipv6: true,
            domain: String::new(),
            https_port: 8443,
            directory: "~/homeport".into(),
            image: "ghcr.io/s-vin/homeport:latest".into(),
            email: String::new(),
        }
    }
}
impl Settings {
    /// What an installed server already uses, to update it as it is
    /// (`release`: what the last check read from the installation).
    pub fn of(server: &Server, release: Option<&Release>) -> Self {
        let mut settings = Self::default();
        // A failed or unfinished installation's choices are not repeated.
        if !server.installed() || !server.ready {
            return settings;
        }
        if let Some(release) = release {
            if !release.image.is_empty() {
                settings.image = release.image.clone();
            }
            settings.email = release.email.clone();
            settings.disable_ipv6 = release.ipv6_off;
        }
        let address = server.panel.trim_start_matches("https://");
        let (name, port) = address.rsplit_once(':').unwrap_or((address, "443"));
        if let Ok(port) = port.parse() {
            settings.https_port = port;
        }
        let domain = name.strip_prefix("panel.").unwrap_or(name);
        if !domain.ends_with(".sslip.io") {
            settings.domain = domain.into();
        }
        settings.panel_login = server.login.clone();
        settings.directory = server.directory.clone();
        settings
    }
    /// The first thing to fix before an installation can start.
    pub fn problem(&self, ssh_port: u16) -> Option<&'static str> {
        let word = |s: &str, extra: &str| {
            !s.is_empty()
                && s.chars()
                    .all(|c| c.is_ascii_alphanumeric() || extra.contains(c))
        };
        // Values go into a single-quoted `.env` line as they are.
        let plain = |s: &str| !s.contains(['\'', '\\']) && !s.contains(char::is_control);
        let ports = [80, ssh_port, self.https_port];
        Some(if !word(&self.panel_login, "_-") {
            "The panel login may contain letters, digits, _ and -."
        } else if !plain(&self.panel_password) || !plain(&self.email) {
            "The panel password and email cannot contain ' or \\."
        } else if !self.domain.is_empty() && !valid_domain(&self.domain) {
            "Enter a domain like example.com, or leave it empty."
        } else if ports.contains(&0) || (1..3).any(|i| ports[..i].contains(&ports[i])) {
            "The SSH and panel ports must differ; port 80 is used for certificates."
        } else if !(self.directory.starts_with('/') || self.directory.starts_with("~/"))
            || self.directory.split('/').any(|part| part == "..")
            || !word(
                self.directory.trim_start_matches('~').trim_matches('/'),
                "/_-.",
            )
        {
            "The folder must start with ~/ or / and contain letters, digits, /, _, - and ."
        } else if !word(&self.image, "/._:@-") {
            "Enter a container image like ghcr.io/owner/homeport:latest."
        } else {
            return None;
        })
    }
}

/// The panel as the panel file tells it.
#[derive(Clone, Debug, PartialEq)]
pub struct Panel {
    pub address: String,
    pub login: String,
    pub password: String,
    pub directory: String,
}
impl Panel {
    pub fn to_file(&self) -> String {
        format!(
            "# Homeport web panel. Homeport reads this file when it connects to this server.\n\
             Panel: {}\nLogin: {}\nPassword: {}\nFolder: {}\n",
            self.address, self.login, self.password, self.directory
        )
    }
    /// `None` without an address, login and password.
    pub fn parse(text: &str) -> Option<Self> {
        let value = |key: &str| {
            text.lines()
                .filter_map(|l| l.split_once(':'))
                .find(|(k, _)| k.trim().eq_ignore_ascii_case(key))
                .map(|(_, v)| v.trim().to_owned())
                .filter(|v| !v.is_empty())
        };
        Some(Self {
            address: value("Panel")?,
            login: value("Login")?,
            password: value("Password")?,
            directory: value("Folder").unwrap_or_default(),
        })
    }
}

pub(crate) fn valid_domain(d: &str) -> bool {
    d.len() <= 253
        && d.parse::<IpAddr>().is_err()
        && d.contains('.')
        && d.split('.').all(|l| {
            !l.is_empty()
                && l.len() <= 63
                && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
                && !l.starts_with('-')
                && !l.ends_with('-')
        })
}

/// An action's progress: the job's steps, the page's status and the log.
pub(crate) struct Progress<'a> {
    pub cx: &'a Cx,
    host: String,
    pub secrets: &'a [String],
    steps: u64,
    done: std::sync::atomic::AtomicU64,
}
impl<'a> Progress<'a> {
    fn new(cx: &'a Cx, host: &str, secrets: &'a [String], steps: u64) -> Self {
        Self {
            cx,
            host: host.trim().to_owned(),
            secrets,
            steps,
            done: 0.into(),
        }
    }
    fn step(&self, text: &str) {
        let done = (self.done).fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        self.cx.progress(done.min(self.steps - 1), Some(self.steps));
        self.cx.update_live(&ACTIVITY, |a| {
            a.status = Status::Working(format!("{text}…"))
        });
        log(self.cx, self.secrets, &format!("▸ {text}"));
        info!("{}: {text}", self.host);
    }
    /// A line of a script: `::step::` is progress, `::error::` the reason
    /// it failed, the rest goes to the log.
    pub fn line(&self, line: &str, reason: &mut Option<String>) {
        if let Some(text) = line.strip_prefix("::step::") {
            self.step(text);
        } else if let Some(text) = line.strip_prefix("::error::") {
            *reason = Some(text.to_owned());
        } else if !line.trim().is_empty() {
            log(self.cx, self.secrets, line);
        }
    }
    fn done(&self, text: &str) {
        info!("{}: {text}", self.host);
        log(self.cx, self.secrets, &format!("✔ {text}"));
    }
}

/// `<address>.sslip.io` resolves to the address itself: a certificate
/// without owning a domain.
fn domain(settings: &Settings, ip: Option<IpAddr>) -> Result<String> {
    if !settings.domain.is_empty() {
        return Ok(settings.domain.clone());
    }
    match ip {
        // 198.18.0.0/15 is where Fake IP answers come from, not a server.
        Some(IpAddr::V4(v4))
            if !(v4.is_private()
                || v4.is_loopback()
                || v4.is_link_local()
                || (v4.octets()[0] == 198 && v4.octets()[1] & 0xfe == 18)) =>
        {
            Ok(format!("{}.sslip.io", v4.to_string().replace('.', "-")))
        }
        _ => bail!("Without a domain the server needs a public IPv4 address. Enter your domain."),
    }
}

/// Lines kept in the log.
const LOG_LINES: usize = 400;

/// Add a line to the log, with the secrets hidden.
pub fn log(cx: &Cx, secrets: &[String], line: &str) {
    let mut line = plain(line.trim_end());
    for secret in secrets {
        if !secret.is_empty() {
            line = line.replace(secret.as_str(), "•••");
        }
    }
    cx.update_live(&LOG, |l| {
        l.push(line);
        let extra = l.len().saturating_sub(LOG_LINES);
        l.drain(..extra);
    });
}

/// `text` without terminal colour codes (`ESC[…m`) that container logs carry.
fn plain(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            // ESC [ parameters, up to the final letter.
            if chars.next() == Some('[') {
                for c in chars.by_ref() {
                    if c.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Sign in with the password, let homeport's key in, read what the server
/// has and save it as a server (the same one when connected before).
pub async fn connect(cx: &Cx, access: &Access) -> Result<Id> {
    if let Some(problem) = access.problem() {
        bail!("{problem}");
    }
    let secrets = access.secrets();
    let progress = Progress::new(cx, &access.host, &secrets, 4);
    let (host, login, port) = (access.host.trim(), access.login.trim(), access.ssh_port);
    progress.step(&format!("Connecting to {host}:{port}"));
    let earlier = (cx.get(&SERVERS).iter())
        .find(|s| s.host == host && s.ssh_port == port && s.ssh_login == login)
        .cloned();
    let key = key(cx)?;
    // Homeport's key first (a server connected before), then the user's own.
    let keys: Vec<_> = [key.clone()].into_iter().chain(user_keys()).collect();
    let auth = match access.password.as_str() {
        "" => Auth::Keys(&keys),
        password => Auth::Password(password),
    };
    let ssh = Ssh::open(cx, host, port, login, auth).await.map_err(|e| {
        match (e.code.as_str(), keys.len()) {
            (KEY_REFUSED, 1) => {
                err("Enter the SSH password: there is no SSH key without a passphrase in ~/.ssh.")
            }
            (KEY_REFUSED, _) => {
                err("The server refused your SSH keys from ~/.ssh. Enter the SSH password.")
            }
            _ => e,
        }
    })?;
    log(cx, &secrets, &format!("Signed in as {login}"));
    if ssh.accepted != Some(0) {
        progress.step("Letting Homeport's key in");
        let (line, data) = public_line(&key)?;
        // A file without a final line break would glue our key to its last one.
        ssh.sh(&format!(
            "umask 077; mkdir -p ~/.ssh; f=~/.ssh/authorized_keys; touch \"$f\"; \
             grep -qF {} \"$f\" || {{ if [ -s \"$f\" ] && [ -n \"$(tail -c1 \"$f\")\" ]; then echo >> \"$f\"; fi; \
             echo {} >> \"$f\"; }}",
            quote(&data),
            quote(&line)
        ))
        .await?;
        // Some servers take no keys at all, or not from this file.
        Ssh::open(cx, host, port, login, Auth::Keys(std::slice::from_ref(&key)))
            .await
            .map_err(|_| {
                err("The server does not accept SSH keys for this login. Turn on PubkeyAuthentication in its SSH settings.")
            })?;
    }
    progress.step("Reading the server");
    let system = ssh
        .sh(". /etc/os-release 2>/dev/null; printf '%s on %s' \"${PRETTY_NAME:-$(uname -s)}\" \"$(uname -m)\"")
        .await?;
    let panel = ssh.panel().await?;
    let mut server = Server {
        id: earlier.as_ref().map_or_else(Id::random, |s| s.id),
        name: earlier.as_ref().map(|s| s.name.clone()).unwrap_or_default(),
        host: host.into(),
        ssh_port: port,
        ssh_login: login.into(),
        system: system.trim().into(),
        sudo_password: matches!(ssh.sudo, Sudo::Missing),
        panel: String::new(),
        login: String::new(),
        password: String::new(),
        directory: String::new(),
        ready: false,
    };
    match (panel, earlier) {
        (Some(panel), _) => adopt(&mut server, panel),
        // An installation that was interrupted stays to be finished.
        (None, Some(earlier)) if earlier.installed() && !earlier.ready => {
            server.panel = earlier.panel;
            server.login = earlier.login;
            server.password = earlier.password;
            server.directory = earlier.directory;
        }
        _ => {}
    }
    let id = server.id;
    progress.done(&match server.installed() {
        true => format!(
            "Connected. Homeport is installed; the panel is at {}",
            server.panel
        ),
        false => "Connected. Homeport is not installed yet.".to_owned(),
    });
    save(cx, server).await?;
    Ok(id)
}

fn adopt(server: &mut Server, panel: Panel) {
    server.panel = panel.address;
    server.login = panel.login;
    server.password = panel.password;
    server.directory = panel.directory;
    server.ready = true;
}

/// What a check found on a server.
pub struct Checked {
    /// `None`: nothing is installed.
    pub health: Option<Health>,
    pub release: Option<Release>,
    pub load: Option<Load>,
}

/// The load, the panel file again (another homeport may have installed or
/// cleaned up meanwhile), then whether the panel answers and which image it runs.
pub async fn check(cx: &Cx, server: &Server) -> Result<Checked> {
    let sudo = cx.live(&SUDO).get(&server.id).cloned().unwrap_or_default();
    let ssh = Ssh::key(cx, server, &sudo).await?;
    let load = ssh.sh(LOAD).await.ok().and_then(|text| Load::parse(&text));
    let mut fresh = server.clone();
    match ssh.panel().await? {
        Some(panel) => adopt(&mut fresh, panel),
        // An unfinished installation has no file yet.
        None if !server.ready => {}
        None => {
            fresh.panel.clear();
            fresh.login.clear();
            fresh.password.clear();
            fresh.directory.clear();
            fresh.ready = false;
        }
    }
    if fresh != *server {
        let found = fresh.clone();
        change(cx, server.id, move |s| installation(s, &found)).await?;
    }
    if !fresh.installed() || !fresh.ready {
        return Ok(Checked {
            health: None,
            release: None,
            load,
        });
    }
    let out = ssh
        .run(
            &format!(
                "curl -sS -o /dev/null -w '%{{http_code}}' --connect-timeout 10 --max-time 20 {}",
                quote(&fresh.panel)
            ),
            b"",
            |_| {},
        )
        .await?;
    // The panel turns away visitors who are not signed in.
    let health = match out.text.trim() {
        "401" | "302" | "303" => Health::Works,
        _ if out.code != Some(0) => Health::Fails("The panel does not answer.".into()),
        code => Health::Fails(format!("The panel answers with HTTP {code}.")),
    };
    Ok(Checked {
        health: Some(health),
        release: release(&ssh, &fresh.directory).await,
        load,
    })
}

/// Busy and total CPU time a second apart, memory, the root disk and the uptime.
const LOAD: &str = "head -n1 /proc/stat; sleep 1; head -n1 /proc/stat; \
    awk '/^MemTotal:/{t=$2} /^MemAvailable:/{a=$2} END{print \"memory\", t, a}' /proc/meminfo; \
    df -Pk / | awk 'NR==2{print \"disk\", $2, $4}'; \
    awk '{print \"uptime\", int($1)}' /proc/uptime";

impl Load {
    fn parse(text: &str) -> Option<Self> {
        let numbers = |line: &str| -> Vec<u64> {
            line.split_whitespace()
                .skip(1)
                .filter_map(|n| n.parse().ok())
                .collect()
        };
        let lines: Vec<&str> = text.lines().collect();
        let line = |key: &str| {
            lines
                .iter()
                .find(|l| l.starts_with(key))
                .map(|l| numbers(l))
        };
        let cpu: Vec<Vec<u64>> = (lines.iter())
            .filter(|l| l.starts_with("cpu "))
            .map(|l| numbers(l))
            .collect();
        // user nice system idle iowait …: idle and iowait are not busy.
        let times = |t: &Vec<u64>| -> Option<(u64, u64)> {
            Some((t.iter().sum(), t.get(3)? + t.get(4).unwrap_or(&0)))
        };
        let (total0, idle0) = times(cpu.first()?)?;
        let (total1, idle1) = times(cpu.get(1)?)?;
        let used = |total: u64, free: u64| match total {
            0 => 0,
            total => (100 * total.saturating_sub(free) / total).min(100) as u8,
        };
        let memory = line("memory")?;
        let disk = line("disk")?;
        Some(Self {
            cpu: used(total1.saturating_sub(total0), idle1.saturating_sub(idle0)),
            memory: used(*memory.first()?, *memory.get(1)?),
            disk: used(*disk.first()?, *disk.get(1)?),
            uptime: *line("uptime")?.first()?,
        })
    }
}

/// The image the panel runs, and whether its registry has a newer one
/// under the same tag. `None` when that cannot be read: sudo asks for a
/// password, the services do not run.
async fn release(ssh: &Ssh, directory: &str) -> Option<Release> {
    if directory.is_empty() {
        return None;
    }
    let script = format!(
        "cd {} || exit 1\n\
         c=$(docker compose ps -q homeport 2>/dev/null)\n\
         [ -n \"$c\" ] || exit 1\n\
         ref=$(docker inspect -f '{{{{.Config.Image}}}}' \"$c\")\n\
         id=$(docker inspect -f '{{{{.Image}}}}' \"$c\") || exit 1\n\
         echo \"image=$ref\"\n\
         docker image inspect -f 'created={{{{.Created}}}}{{{{range .RepoDigests}}}} digest={{{{.}}}}{{{{end}}}}' \"$id\" || exit 1\n\
         echo \"version=$(docker exec \"$c\" /app/homeport --version 2>/dev/null)\"\n\
         echo \"services=$(docker compose ps -q --status running | wc -l) $(docker compose ps -aq | wc -l)\"\n\
         grep '^ACME_EMAIL=' .env\n\
         [ -f /etc/sysctl.d/99-homeport-disable-ipv6.conf ] && echo ipv6=off\n\
         exit 0\n",
        quote(directory)
    );
    // A stuck container must not hold the check.
    let (command, input) = ssh.as_root(&script)?;
    let run = ssh.run(&command, input, |_| {});
    let out = tokio::time::timeout(Duration::from_secs(30), run)
        .await
        .ok()?
        .ok()?;
    if out.code != Some(0) {
        return None;
    }
    let running = Running::parse(&out.text)?;
    // A locally built image has no digest to compare.
    let update = match running.digests.is_empty() {
        true => false,
        false => published(ssh, &running.image)
            .await
            .is_some_and(|d| !running.digests.contains(&d)),
    };
    Some(Release {
        version: running.version(),
        update,
        image: running.image,
        email: running.email,
        ipv6_off: running.ipv6_off,
        services: running.services,
    })
}

/// What `release` reads from Docker on the server.
#[derive(Debug, Default, PartialEq)]
struct Running {
    image: String,
    /// "2026-11-20T12:00:00.123Z".
    created: String,
    /// The digests the image was pulled at.
    digests: Vec<String>,
    /// Empty when the image's homeport does not tell it.
    version: String,
    email: String,
    ipv6_off: bool,
    services: Option<(u32, u32)>,
}
impl Running {
    fn parse(text: &str) -> Option<Self> {
        let mut running = Self::default();
        for line in text.lines() {
            if let Some(image) = line.strip_prefix("image=") {
                running.image = image.trim().into();
            } else if let Some(version) = line.strip_prefix("version=") {
                let version = version.trim().strip_prefix("homeport ").unwrap_or_default();
                running.version = version.into();
            } else if let Some(email) = line.strip_prefix("ACME_EMAIL=") {
                running.email = email.trim().trim_matches('\'').into();
            } else if line.trim() == "ipv6=off" {
                running.ipv6_off = true;
            } else if let Some(counts) = line.strip_prefix("services=") {
                let mut n = counts.split_whitespace().filter_map(|n| n.parse().ok());
                running.services = n.next().zip(n.next());
            } else {
                for word in line.split_whitespace() {
                    if let Some(created) = word.strip_prefix("created=") {
                        running.created = created.into();
                    } else if let Some(digest) = word.strip_prefix("digest=") {
                        running
                            .digests
                            .push(digest.rsplit('@').next().unwrap_or_default().into());
                    }
                }
            }
        }
        (!running.image.is_empty()).then_some(running)
    }
    /// "0.2.0 · built 2026-11-20".
    fn version(&self) -> String {
        let built = self.created.get(..10).unwrap_or_default();
        match (self.version.as_str(), built) {
            (version, "") => version.into(),
            ("", built) => format!("Built {built}"),
            (version, built) => format!("{version} · built {built}"),
        }
    }
}

pub async fn install(cx: &Cx, server: &Server, settings: &Settings, sudo: &str) -> Result<()> {
    if let Some(problem) = settings.problem(server.ssh_port) {
        bail!("{problem}");
    }
    let secrets = [sudo.to_owned(), settings.panel_password.clone()];
    let progress = Progress::new(cx, &server.host, &secrets, 8);
    progress.step(&format!("Connecting to {}", server.host));
    let ssh = Ssh::key(cx, server, sudo).await?;
    if matches!(ssh.sudo, Sudo::Missing) {
        bail!("Enter the password for sudo.");
    }
    let address = ssh.address().await;
    if settings.disable_ipv6 && address.is_some_and(|ip| ip.is_ipv6()) {
        bail!(
            "This connection uses IPv6. Connect the server by its IPv4 address, or leave IPv6 on."
        );
    }
    let home = ssh.home().await?;
    let directory = ssh.resolve(&settings.directory).await?;
    let domain = domain(settings, address)?;
    let (panel, auth) = (format!("panel.{domain}"), format!("auth.{domain}"));
    // Installing again updates the installation, with the same panel
    // password unless a new one is given.
    let record = Server {
        panel: format!("https://{panel}:{}", settings.https_port),
        login: settings.panel_login.clone(),
        password: match settings.panel_password.as_str() {
            "" if server.installed() => server.password.clone(),
            "" => format!("{}{}", Id::random(), Id::random()),
            chosen => chosen.into(),
        },
        directory: directory.clone(),
        ready: false,
        ..server.clone()
    };
    let env: String = [
        ("HOMEPORT_PANEL_DOMAIN", panel.as_str()),
        ("HOMEPORT_AUTH_DOMAIN", auth.as_str()),
        ("DATA_DIR", &format!("{directory}/data")),
        ("TINYAUTH_USERNAME", &record.login),
        ("TINYAUTH_PASSWORD", &record.password),
        ("HTTPS_PORT", &settings.https_port.to_string()),
        ("HOMEPORT_IMAGE", &settings.image),
        ("ACME_EMAIL", &settings.email),
    ]
    .iter()
    .map(|(key, value)| format!("{key}='{value}'\n"))
    .collect();

    progress.step(&format!("Uploading the installation to {directory}"));
    let stage = ssh.stage().await?;
    let stage = stage.as_str();
    let script = format!(
        "DEST={} STAGE={} HOME_DIR={} PANEL={} AUTH={} HTTPS_PORT={} DISABLE_IPV6={}\n{}",
        quote(&directory),
        quote(stage),
        quote(&home),
        quote(&record.panel),
        quote(&format!("https://{auth}:{}", settings.https_port)),
        settings.https_port,
        u8::from(settings.disable_ipv6),
        include_str!("install.sh"),
    );
    let files: [(&str, &[u8]); 4] = [
        (
            "compose.yaml",
            include_bytes!("../../../docker/compose.yaml"),
        ),
        ("Caddyfile", include_bytes!("../../../docker/Caddyfile")),
        (".env", env.as_bytes()),
        ("install.sh", script.as_bytes()),
    ];
    let result = async {
        for (name, bytes) in files {
            ssh.upload(&format!("{stage}/{name}"), bytes).await?;
        }
        cx.checkpoint()?;
        // Saved before the server changes: its password is never lost.
        let saving = record.clone();
        change(cx, server.id, move |s| installation(s, &saving)).await?;
        let (mut reason, mut created) = (None, false);
        let script = format!("{stage}/install.sh");
        // An unknown outcome on the server keeps the record as it is.
        let outcome = ssh.run_as_root(cx, &script, |line| match line {
            "::created::" => created = true,
            line => progress.line(line, &mut reason),
        });
        match outcome.await? {
            Output { code: Some(0), .. } => {
                let file = Panel {
                    address: record.panel.clone(),
                    login: record.login.clone(),
                    password: record.password.clone(),
                    directory: directory.clone(),
                };
                ssh.upload(&format!("{home}/{PANEL_FILE}"), file.to_file().as_bytes())
                    .await?;
                progress.done(&format!("Installed. The panel is at {}", record.panel));
                change(cx, server.id, |s| s.ready = true).await
            }
            // The script stopped with a reason; what it set up stays for the next run.
            Output { text, .. } => {
                if !created {
                    // Nothing of this installation is on the server: as before it.
                    let before = server.clone();
                    change(cx, server.id, move |s| installation(s, &before)).await?;
                }
                Err(err(reason.unwrap_or_else(|| {
                    last_lines("The installation", &text, &secrets)
                })))
            }
        }
    }
    .await;
    let _ = ssh.sh(&format!("rm -rf -- {}", quote(stage))).await;
    result
}

/// Use the VPS's existing Compose configuration; only replace Homeport.
pub async fn update(cx: &Cx, server: &Server, sudo: &str) -> Result<()> {
    if !server.installed() || server.directory.is_empty() {
        bail!("Homeport is not installed on this server.");
    }
    let secrets = [sudo.to_owned(), server.password.clone()];
    let progress = Progress::new(cx, &server.host, &secrets, 3);
    progress.step(&format!("Connecting to {}", server.host));
    let ssh = Ssh::key(cx, server, sudo).await?;
    let home = ssh.home().await?;
    let body = format!(
        "DEST={} HOME_DIR={}\n{}",
        quote(&server.directory),
        quote(&home),
        include_str!("update.sh"),
    );
    ssh.script(&progress, "Updating Homeport", body).await?;
    progress.done("Homeport updated");
    Ok(())
}

pub async fn restart(cx: &Cx, server: &Server, sudo: &str) -> Result<()> {
    if !server.installed() {
        bail!("Homeport is not installed on this server.");
    }
    let secrets = [sudo.to_owned()];
    let progress = Progress::new(cx, &server.host, &secrets, 3);
    progress.step(&format!("Connecting to {}", server.host));
    let ssh = Ssh::key(cx, server, sudo).await?;
    let body = format!(
        "set -eu\ncd {}\necho '::step::Restarting the services'\ndocker compose restart 2>&1\n",
        quote(&server.directory)
    );
    ssh.script(&progress, "Restarting", body).await?;
    progress.done("Restarted");
    Ok(())
}

/// The last lines of homeport's services, into the log.
pub async fn logs(cx: &Cx, server: &Server, sudo: &str) -> Result<()> {
    if !server.installed() || server.directory.is_empty() {
        bail!("Homeport is not installed on this server.");
    }
    let secrets = [sudo.to_owned(), server.password.clone()];
    let progress = Progress::new(cx, &server.host, &secrets, 3);
    progress.step(&format!("Connecting to {}", server.host));
    let ssh = Ssh::key(cx, server, sudo).await?;
    let body = format!(
        "set -eu\ncd {}\necho '::step::Reading the logs'\n\
         docker compose logs --no-color --tail {LOG_TAIL} 2>&1\n",
        quote(&server.directory)
    );
    ssh.script(&progress, "Reading the logs", body).await?;
    progress.done(&format!("The last {LOG_TAIL} lines of each service"));
    Ok(())
}
/// Lines of each service in the logs; the three of them fit in the log.
const LOG_TAIL: usize = 100;

/// Remove homeport (containers, images, files), the panel file and
/// homeport's key; Docker and the system settings stay. Then the server
/// leaves the list.
pub async fn clean(cx: &Cx, server: &Server, sudo: &str) -> Result<()> {
    let secrets = [sudo.to_owned()];
    let progress = Progress::new(cx, &server.host, &secrets, 5);
    progress.step(&format!("Connecting to {}", server.host));
    let ssh = Ssh::key(cx, server, sudo).await?;
    let home = ssh.home().await?;
    let directory = match server.directory.as_str() {
        "" => ssh.resolve(&Settings::default().directory).await?,
        directory => directory.to_owned(),
    };
    let body = format!(
        "DEST={} HOME_DIR={}\n{}",
        quote(&directory),
        quote(&home),
        include_str!("uninstall.sh"),
    );
    ssh.script(&progress, "Cleaning up", body).await?;
    progress.step("Removing Homeport's key");
    let (_, data) = public_line(&key(cx)?)?;
    // grep exits with 1 when no line is left, 2 on an error: then the file stays.
    ssh.sh(&format!(
        "f=~/.ssh/authorized_keys; [ -f \"$f\" ] || exit 0; grep -vF {} \"$f\" > \"$f.homeport\"; \
         rc=$?; if [ $rc -le 1 ]; then cat \"$f.homeport\" > \"$f\"; fi; rm -f \"$f.homeport\"; [ $rc -le 1 ]",
        quote(&data)
    ))
    .await?;
    progress.done(&format!("Cleaned up {}", server.host));
    Ok(())
}

/// Change a server that is still in the list: a check or an action that
/// finishes after Forget does not bring it back, nor undo a rename.
async fn change(cx: &Cx, id: Id, f: impl FnOnce(&mut Server) + Send + 'static) -> Result<()> {
    cx.write(move |w| {
        w.update(&SERVERS, |all| {
            if let Some(server) = all.iter_mut().find(|s| s.id == id) {
                f(server);
            }
        });
        Ok(())
    })
    .await
}
/// The installation of `from` (panel, sign-in, folder) on `to`.
fn installation(to: &mut Server, from: &Server) {
    to.panel = from.panel.clone();
    to.login = from.login.clone();
    to.password = from.password.clone();
    to.directory = from.directory.clone();
    to.ready = from.ready;
}

/// Add a server, or replace the one connected before.
async fn save(cx: &Cx, record: Server) -> Result<()> {
    cx.write(move |w| {
        w.update(&SERVERS, |all| {
            match all.iter_mut().find(|s| s.id == record.id) {
                Some(saved) => *saved = record,
                None => all.push(record),
            }
        });
        Ok(())
    })
    .await
}

/// The end of the server's output for a failure the script did not explain.
pub(crate) fn last_lines(what: &str, text: &str, secrets: &[String]) -> String {
    let lines: Vec<&str> = text
        .lines()
        .filter(|l| !l.trim().is_empty() && !l.starts_with("::"))
        .collect();
    let mut tail = lines[lines.len().saturating_sub(8)..].join("\n");
    for secret in secrets.iter().filter(|s| !s.is_empty()) {
        tail = tail.replace(secret.as_str(), "•••");
    }
    format!("{what} failed on the server:\n{tail}")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unsafe_settings_and_port_collisions_are_rejected() {
        let ok = Settings::default();
        assert_eq!(ok.problem(22), None);
        let rejected = |change: fn(&mut Settings)| {
            let mut s = Settings::default();
            change(&mut s);
            s.problem(22).is_some()
        };
        for directory in [
            "/",
            "~",
            "~/",
            "/srv/../etc",
            "/srv/a;id",
            "relative",
            "~user/x",
            "/srv/a b",
        ] {
            let s = Settings {
                directory: directory.into(),
                ..Settings::default()
            };
            assert!(s.problem(22).is_some(), "{directory}");
        }
        assert_eq!(
            ok.problem(8443),
            Some("The SSH and panel ports must differ; port 80 is used for certificates.")
        );
        assert!(rejected(|s| s.https_port = 80));
        assert!(rejected(|s| s.domain = "example.com;id".into()));
        assert!(rejected(|s| s.panel_password = "a'b".into()));
        assert!(rejected(
            |s| s.panel_password = "a\nHOMEPORT_IMAGE=evil".into()
        ));
        assert!(rejected(|s| s.panel_login = "a b".into()));
        assert!(rejected(|s| s.image = "image; rm".into()));
        assert!(!rejected(|s| s.panel_password = "p@$$ w0rd \"!".into()));
        assert!(!rejected(|s| s.directory = "/opt/homeport".into()));
        assert!(Access::default().problem().is_some());
        let access = Access {
            host: "203.0.113.1".into(),
            ..Access::default()
        };
        assert_eq!(access.problem(), None, "a key needs no password");
    }
    #[test]
    fn the_panel_file_reads_back_what_was_written() {
        let panel = Panel {
            address: "https://panel.203-0-113-7.sslip.io:8443".into(),
            login: "admin".into(),
            password: "p@ss: word".into(),
            directory: "/root/homeport".into(),
        };
        assert_eq!(Panel::parse(&panel.to_file()), Some(panel));
        assert_eq!(Panel::parse(""), None);
        assert_eq!(Panel::parse("Panel: https://x\nLogin: admin\n"), None);
    }
    #[test]
    fn an_installed_server_is_updated_with_its_own_settings() {
        let server = Server {
            id: Id::random(),
            name: String::new(),
            host: "203.0.113.7".into(),
            ssh_port: 22,
            ssh_login: "root".into(),
            system: String::new(),
            sudo_password: false,
            panel: "https://panel.example.com:9443".into(),
            login: "me".into(),
            password: "secret".into(),
            directory: "/srv/homeport".into(),
            ready: true,
        };
        let s = Settings::of(&server, None);
        assert_eq!(
            (s.domain.as_str(), s.https_port, s.panel_login.as_str()),
            ("example.com", 9443, "me")
        );
        assert_eq!(s.directory, "/srv/homeport");
        let sslip = Server {
            panel: "https://panel.203-0-113-7.sslip.io:8443".into(),
            ..server
        };
        assert_eq!(Settings::of(&sslip, None).domain, "");
        let release = Release {
            image: "ghcr.io/me/homeport:edge".into(),
            email: "me@example.com".into(),
            ..Release::default()
        };
        let s = Settings::of(&sslip, Some(&release));
        assert_eq!(
            (s.image.as_str(), s.email.as_str(), s.disable_ipv6),
            ("ghcr.io/me/homeport:edge", "me@example.com", false)
        );
    }
    #[test]
    fn the_automatic_domain_needs_a_public_ipv4_address() {
        let s = Settings::default();
        assert_eq!(
            domain(&s, "203.0.113.7".parse().ok()).unwrap(),
            "203-0-113-7.sslip.io"
        );
        assert!(domain(&s, "192.168.1.5".parse().ok()).is_err());
        assert!(domain(&s, "2001:db8::1".parse().ok()).is_err());
        let own = Settings {
            domain: "example.com".into(),
            ..s
        };
        assert_eq!(
            domain(&own, "2001:db8::1".parse().ok()).unwrap(),
            "example.com"
        );
    }
    #[test]
    fn a_failure_shows_the_end_of_the_output_without_the_password() {
        let text = "::step::Checking\nok\n\nE: password broke apt\n";
        assert_eq!(
            last_lines("The installation", text, &["password".into()]),
            "The installation failed on the server:\nok\nE: ••• broke apt"
        );
    }
    #[test]
    fn the_running_image_is_read_from_docker() {
        let text = "image=ghcr.io/s-vin/homeport:latest\n\
            created=2026-11-20T12:00:00.5Z digest=ghcr.io/s-vin/homeport@sha256:aa\n\
            version=homeport 0.2.0\n";
        let running = Running::parse(text).unwrap();
        assert_eq!(running.digests, ["sha256:aa"]);
        assert_eq!(running.version(), "0.2.0 · built 2026-11-20");
        assert_eq!(running.services, None);
        let full = Running::parse(&format!(
            "{text}services=2 3\nACME_EMAIL='me@example.com'\nipv6=off\n"
        ))
        .unwrap();
        assert_eq!(full.services, Some((2, 3)));
        assert_eq!(full.email, "me@example.com");
        assert!(full.ipv6_off);
        let old = Running::parse("image=x\ncreated=2026-11-20T12:00:00Z\nversion=\n").unwrap();
        assert_eq!(old.version(), "Built 2026-11-20");
        assert_eq!(Running::parse("version=\n"), None);
    }
    #[test]
    fn colour_codes_are_taken_out_of_the_output() {
        assert_eq!(plain("\u{1b}[32mINFO\u{1b}[0m started"), "INFO started");
    }
    #[test]
    fn the_load_is_read_from_proc() {
        let text = "cpu  100 0 100 700 100 0 0 0 0 0\n\
            cpu  150 0 150 750 150 0 0 0 0 0\n\
            memory 1000 250\ndisk 2000 1500\nuptime 90061\n";
        assert_eq!(
            Load::parse(text),
            Some(Load {
                cpu: 50,
                memory: 75,
                disk: 25,
                uptime: 90061
            })
        );
        assert_eq!(Load::parse("memory 1 1\n"), None);
    }
}
