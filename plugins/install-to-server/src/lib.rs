//! Manages homeport on the user's own Linux servers (VPS in the interface)
//! over SSH. Connecting adds a server: homeport signs in with the password
//! (or the user's own key from `~/.ssh`) once, then with its own SSH key. A
//! server that cannot be reached directly is reached through the proxy;
//! while homeport runs, a local port forwards to each server's SSH, for `ssh`
//! in a terminal. Servers are checked every few minutes: the panel, the
//! image and the load.
//!
//! Installing sets up the app with its web panel (the Compose stack from
//! `docker/`); the panel's address and sign-in are kept on the server in
//! `~/homeport-panel.txt`, so any homeport that connects later finds them.
//! Cleaning up takes homeport away again; Docker and the system stay.
use homeport_kernel::prelude::*;
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, time::Duration};
pub mod deploy;
mod forward;
mod page;
mod registry;
mod ssh;

pub static PLUGIN: Plugin = Plugin {
    id: "install-to-server",
    name: "Install to server",
    description: "Connect your VPS over SSH, install Homeport with its web panel on them and manage it.",
    platforms: Platform::NATIVE,
    migrations: homeport_kernel::migrations!(),
    setup,
    ..Plugin::DEFAULT
};

/// A server connected from here.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Table)]
#[table(name = "install_to_server_servers")]
pub struct Server {
    pub id: Id,
    /// What the user calls the server; empty: its host.
    pub name: String,
    pub host: String,
    pub ssh_port: u16,
    pub ssh_login: String,
    /// "Ubuntu 24.04 LTS on x86_64".
    pub system: String,
    /// The login is not root and sudo asks for its password: actions that
    /// change the server ask for it too.
    pub sudo_password: bool,
    /// Address of the web panel; empty while homeport is not installed.
    pub panel: String,
    pub login: String,
    pub password: String,
    /// The installation folder on the server.
    pub directory: String,
    /// False while it is being installed, and when that was interrupted.
    pub ready: bool,
}
impl Server {
    /// The name, or the host while it has none.
    pub fn title(&self) -> &str {
        match self.name.trim() {
            "" => &self.host,
            name => name,
        }
    }
    pub fn installed(&self) -> bool {
        !self.panel.is_empty()
    }
}
pub static SERVERS: State<Vec<Server>> = State::new("install-to-server.servers");

/// What the current or last action does, or why it failed.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Status {
    #[default]
    Idle,
    Working(String),
    Failed(String),
}
/// The action on a server (`None`: connecting a new one).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Activity {
    pub server: Option<Id>,
    pub status: Status,
    /// Its output is what the user asked for (Logs): every line is shown,
    /// not only the steps.
    pub verbose: bool,
}
pub static ACTIVITY: Live<Activity> = Live::new("install-to-server.activity");
/// What the last action did and what the server answered, line by line,
/// without secrets.
pub static LOG: Live<Vec<String>> = Live::new("install-to-server.log");

/// Whether the server answers over SSH and its web panel answers.
#[derive(Clone, Debug, PartialEq)]
pub enum Health {
    Checking,
    Works,
    Fails(String),
    /// homeport cannot sign in over SSH.
    Offline(String),
}
pub static HEALTH: Live<HashMap<Id, Health>> = Live::new("install-to-server.health");

/// The homeport image an installed server runs, and how it was installed.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Release {
    /// "0.2.0 · built 2026-11-20".
    pub version: String,
    /// Its registry has a newer image under the same tag: Update installs it.
    pub update: bool,
    pub image: String,
    /// The Let's Encrypt contact of the installation.
    pub email: String,
    pub ipv6_off: bool,
    /// Running and all services.
    pub services: Option<(u32, u32)>,
}
pub static RELEASES: Live<HashMap<Id, Release>> = Live::new("install-to-server.releases");

/// How busy a server is, in percent, and how long it has been up.
#[derive(Clone, Debug, PartialEq)]
pub struct Load {
    pub cpu: u8,
    pub memory: u8,
    pub disk: u8,
    pub uptime: u64,
}
pub static LOADS: Live<HashMap<Id, Load>> = Live::new("install-to-server.loads");

/// The way to a server's SSH that worked last.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Route {
    Direct,
    /// Through the proxy, by the ordinary rules.
    Proxy,
}
/// An SSH address: host and port.
pub type Address = (String, u16);
pub static ROUTES: Live<HashMap<Address, Route>> = Live::new("install-to-server.routes");

/// The key a server showed at the last connection.
#[derive(Clone, Debug, PartialEq)]
pub struct HostKey {
    /// "SHA256:…".
    pub fingerprint: String,
    /// It differs from the key remembered at the first connection: homeport
    /// refuses to sign in until the user trusts it.
    pub changed: bool,
}
pub static HOST_KEYS: Live<HashMap<Address, HostKey>> = Live::new("install-to-server.host-keys");

/// Passwords for sudo that worked, until homeport quits; never saved.
pub static SUDO: Live<HashMap<Id, String>> = Live::new("install-to-server.sudo");

/// The local port that forwards to each server's SSH (see `forward`).
pub static FORWARDS: Live<HashMap<Id, u16>> = Live::new("install-to-server.forwards");

/// Sign in with the SSH password, let homeport's key in and add the server
/// (with its panel, when homeport is installed there already).
pub struct Connect(pub deploy::Access);
impl Op for Connect {
    type Reply = Id;
    const SAVES: bool = true;
    fn job(&self) -> Option<JobSpec> {
        Some(JobSpec::keyed("connect", "Connect VPS").page(&PLUGIN))
    }
}

/// Install homeport on a connected server, or update its installation.
pub struct Install {
    pub id: Id,
    pub settings: deploy::Settings,
    /// For logins whose sudo asks for a password.
    pub sudo: String,
}
impl Op for Install {
    type Reply = ();
    const SAVES: bool = true;
    fn job(&self) -> Option<JobSpec> {
        Some(JobSpec::keyed(format!("install-{}", self.id), "Install on VPS").page(&PLUGIN))
    }
}

/// Update only the Homeport image, preserving the installed stack and its data.
pub struct Update {
    pub id: Id,
    pub sudo: String,
}
impl Op for Update {
    type Reply = ();
    fn job(&self) -> Option<JobSpec> {
        Some(JobSpec::keyed(format!("update-{}", self.id), "Update Homeport").page(&PLUGIN))
    }
}

/// Restart homeport's services on the server.
pub struct Restart {
    pub id: Id,
    pub sudo: String,
}
impl Op for Restart {
    type Reply = ();
    fn job(&self) -> Option<JobSpec> {
        Some(JobSpec::keyed(format!("restart-{}", self.id), "Restart VPS").page(&PLUGIN))
    }
}

/// Show the last lines of homeport's services in the output.
pub struct Logs {
    pub id: Id,
    pub sudo: String,
}
impl Op for Logs {
    type Reply = ();
    fn job(&self) -> Option<JobSpec> {
        Some(JobSpec::keyed(format!("logs-{}", self.id), "Read VPS logs").page(&PLUGIN))
    }
}

/// Remove homeport, everything its installer added and homeport's SSH key
/// from the server; then the server leaves the list.
pub struct Clean {
    pub id: Id,
    pub sudo: String,
}
impl Op for Clean {
    type Reply = ();
    const SAVES: bool = true;
    fn job(&self) -> Option<JobSpec> {
        Some(JobSpec::keyed(format!("clean-{}", self.id), "Clean up VPS").page(&PLUGIN))
    }
}

/// Sign in, read the load, the panel file again and check that the panel answers.
pub struct Check(pub Id);
impl Op for Check {
    type Reply = ();
    fn job(&self) -> Option<JobSpec> {
        Some(JobSpec::keyed(format!("check-{}", self.0), "Check VPS").quiet())
    }
}

/// Check every server.
pub struct CheckAll;
impl Op for CheckAll {
    type Reply = ();
    fn job(&self) -> Option<JobSpec> {
        Some(JobSpec::keyed("check-all", "Check VPS").quiet())
    }
}

/// Forget the key remembered for an SSH address, so the next connection
/// remembers the one the server shows now (after the server was reinstalled).
pub struct TrustKey(pub Address);
impl Op for TrustKey {
    type Reply = ();
}

/// How often servers are checked.
const CHECK_EVERY: Duration = Duration::from_secs(300);

fn setup(p: &mut Setup) -> Result<()> {
    p.list(&SERVERS);
    p.live(&ACTIVITY, Activity::default);
    p.live(&LOG, Vec::new);
    p.live(&HEALTH, HashMap::new);
    p.live(&RELEASES, HashMap::new);
    p.live(&LOADS, HashMap::new);
    p.live(&ROUTES, HashMap::new);
    p.live(&HOST_KEYS, HashMap::new);
    p.live(&SUDO, HashMap::new);
    p.live(&FORWARDS, HashMap::new);
    p.handle(connect);
    p.handle(install);
    p.handle(update);
    p.handle(restart);
    p.handle(logs);
    p.handle(clean);
    p.handle(check);
    p.handle(check_all);
    p.handle(trust_key);
    p.every(
        "check",
        |snap| (!snap.get(&SERVERS).is_empty()).then_some(CHECK_EVERY),
        || CheckAll,
    );
    p.task("forwards", forward::run);
    p.page::<page::ServersPage>(PageSpec {
        title: "Install to server",
        icon: Icon::Terminal,
        order: 85,
    });
    Ok(())
}

fn record(cx: &Cx, id: Id) -> Result<Server> {
    (cx.get(&SERVERS).iter())
        .find(|s| s.id == id)
        .cloned()
        .ok_or_else(|| Error::msg("This server is no longer in the list."))
}

async fn connect(cx: Cx, Connect(access): Connect) -> Result<Id> {
    cx.failure_title(format!("Couldn't connect {}", access.host.trim()));
    start(&cx, None, false);
    let result = deploy::connect(&cx, &access).await;
    let id = finish(&cx, &access.secrets(), result)?;
    cx.spawn(Check(id))?;
    Ok(id)
}

async fn install(cx: Cx, op: Install) -> Result<()> {
    let server = record(&cx, op.id)?;
    cx.failure_title(format!("Couldn't install on {}", server.title()));
    start(&cx, Some(op.id), false);
    let secrets = [op.sudo.clone(), op.settings.panel_password.clone()];
    let result = deploy::install(&cx, &server, &op.settings, &op.sudo).await;
    let result = finish(&cx, &secrets, result);
    if result.is_ok() {
        cx.spawn(Check(op.id))?;
    }
    result
}

async fn update(cx: Cx, op: Update) -> Result<()> {
    let server = record(&cx, op.id)?;
    cx.failure_title(format!("Couldn't update {}", server.title()));
    start(&cx, Some(op.id), false);
    let result = deploy::update(&cx, &server, &op.sudo).await;
    let result = finish(&cx, &[op.sudo, server.password.clone()], result);
    cx.spawn(Check(op.id))?;
    result
}

async fn restart(cx: Cx, op: Restart) -> Result<()> {
    let server = record(&cx, op.id)?;
    cx.failure_title(format!("Couldn't restart {}", server.title()));
    start(&cx, Some(op.id), false);
    let result = deploy::restart(&cx, &server, &op.sudo).await;
    let result = finish(&cx, &[op.sudo], result);
    if result.is_ok() {
        cx.summary(format!("Restarted Homeport on {}", server.title()));
        cx.spawn(Check(op.id))?;
    }
    result
}

async fn logs(cx: Cx, op: Logs) -> Result<()> {
    let server = record(&cx, op.id)?;
    cx.failure_title(format!("Couldn't read the logs of {}", server.title()));
    start(&cx, Some(op.id), true);
    let result = deploy::logs(&cx, &server, &op.sudo).await;
    finish(&cx, &[op.sudo, server.password.clone()], result)
}

async fn clean(cx: Cx, op: Clean) -> Result<()> {
    let server = record(&cx, op.id)?;
    cx.failure_title(format!("Couldn't clean up {}", server.title()));
    start(&cx, Some(op.id), false);
    let result = deploy::clean(&cx, &server, &op.sudo).await;
    let result = finish(&cx, &[op.sudo], result);
    if result.is_ok() {
        cx.summary(format!("Cleaned up {}", server.title()));
        forget(&cx, op.id).await?;
    }
    result
}

async fn check(cx: Cx, Check(id): Check) -> Result<()> {
    let server = record(&cx, id)?;
    // The first check of a server says so; later ones keep the last answer meanwhile.
    if !cx.live(&HEALTH).contains_key(&id) {
        put(&cx, &HEALTH, id, Some(Health::Checking));
    }
    let checked = match deploy::check(&cx, &server).await {
        Ok(checked) => checked,
        Err(e) if e.cancelled() => return Err(e),
        Err(e) => {
            put(&cx, &HEALTH, id, Some(Health::Offline(e.message)));
            put(&cx, &LOADS, id, None);
            return Ok(());
        }
    };
    // An unreadable image keeps what was read before.
    let release_known = checked.health.is_none() || checked.release.is_some();
    put(&cx, &HEALTH, id, checked.health);
    if release_known {
        put(&cx, &RELEASES, id, checked.release);
    }
    put(&cx, &LOADS, id, checked.load);
    Ok(())
}

async fn check_all(cx: Cx, _: CheckAll) -> Result<()> {
    for server in cx.get(&SERVERS).iter() {
        cx.spawn(Check(server.id))?;
    }
    Ok(())
}

async fn trust_key(cx: Cx, TrustKey(address): TrustKey) -> Result<()> {
    ssh::forget_host_key(&cx, &address)?;
    cx.update_live(&HOST_KEYS, |k| drop(k.remove(&address)));
    let (host, port) = &address;
    info!("{host}: the server's new SSH key is trusted");
    for server in cx.get(&SERVERS).iter() {
        if server.host == *host && server.ssh_port == *port {
            cx.spawn(Check(server.id))?;
        }
    }
    Ok(())
}

/// Take a server out of the list and out of what is known about it.
async fn forget(cx: &Cx, id: Id) -> Result<()> {
    put(cx, &HEALTH, id, None);
    put(cx, &RELEASES, id, None);
    put(cx, &LOADS, id, None);
    put(cx, &SUDO, id, None);
    cx.write(move |w| {
        w.update(&SERVERS, |all| all.retain(|s| s.id != id));
        Ok(())
    })
    .await
}

/// A server's entry in a live map; `None` takes it out.
fn put<T: Clone + PartialEq + Send + Sync + 'static>(
    cx: &Cx,
    state: &'static Live<HashMap<Id, T>>,
    id: Id,
    value: Option<T>,
) {
    cx.update_live(state, |all| match value {
        Some(value) => drop(all.insert(id, value)),
        None => drop(all.remove(&id)),
    });
}

fn start(cx: &Cx, server: Option<Id>, verbose: bool) {
    cx.set_live(&LOG, Vec::new());
    cx.set_live(
        &ACTIVITY,
        Activity {
            server,
            status: Status::Working("Starting…".into()),
            verbose,
        },
    );
}

/// The outcome in the log and in the page's status.
fn finish<T>(cx: &Cx, secrets: &[String], result: Result<T>) -> Result<T> {
    if let Err(e) = result.as_ref()
        && !e.cancelled()
    {
        deploy::log(cx, secrets, &format!("✖ {}", e.message));
    }
    let status = match &result {
        Ok(_) => Status::Idle,
        Err(e) if e.cancelled() => Status::Idle,
        Err(e) => Status::Failed(e.message.clone()),
    };
    cx.update_live(&ACTIVITY, |a| a.status = status);
    result
}
