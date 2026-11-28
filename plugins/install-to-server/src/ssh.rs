//! Signing in to a server over SSH, directly or through the proxy, and
//! running commands there; homeport's own key and the servers' keys it trusts.
use crate::{
    Address, HOST_KEYS, HostKey, ROUTES, Route, SUDO, Server,
    deploy::{PANEL_FILE, Panel, Progress, last_lines},
};
use homeport_kernel::prelude::*;
use russh::keys::{
    HashAlg, PrivateKey, PrivateKeyWithHashAlg,
    ssh_key::{
        LineEnding,
        private::{Ed25519Keypair, KeypairData},
    },
};
use std::{
    net::IpAddr,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::net::TcpStream;

pub(crate) fn err(e: impl std::fmt::Display) -> Error {
    Error::msg(e.to_string())
}
/// One shell argument.
pub(crate) fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// Where homeport's own SSH key is kept: in the plugin's data folder.
pub fn key_file(data_dir: &Path) -> PathBuf {
    data_dir.join("id_ed25519")
}
/// Homeport's own SSH key, made at the first connection.
pub(crate) fn key(cx: &Cx) -> Result<PrivateKey> {
    let path = key_file(&cx.data_dir());
    if let Ok(text) = std::fs::read_to_string(&path) {
        return PrivateKey::from_openssh(text).map_err(err);
    }
    let pair = Ed25519Keypair::from_seed(&random_bytes::<32>());
    let key = PrivateKey::new(KeypairData::Ed25519(pair), "homeport").map_err(err)?;
    let text = key.to_openssh(LineEnding::LF).map_err(err)?;
    let _ = std::fs::create_dir_all(cx.data_dir());
    let mut file = std::fs::OpenOptions::new();
    file.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut file, 0o600);
    std::io::Write::write_all(&mut file.open(&path).map_err(err)?, text.as_bytes()).map_err(err)?;
    Ok(key)
}
/// The user's own keys without a passphrase, from `~/.ssh`.
pub(crate) fn user_keys() -> Vec<PrivateKey> {
    let Some(home) = std::env::home_dir() else {
        return Vec::new();
    };
    ["id_ed25519", "id_ecdsa", "id_rsa"]
        .iter()
        .filter_map(|name| std::fs::read_to_string(home.join(".ssh").join(name)).ok())
        .filter_map(|text| PrivateKey::from_openssh(text).ok())
        .filter(|key| !key.is_encrypted())
        .collect()
}
/// The key's `authorized_keys` line and the part that identifies it.
pub(crate) fn public_line(key: &PrivateKey) -> Result<(String, String)> {
    let line = key.public_key().to_openssh().map_err(err)?;
    let data = line.split(' ').nth(1).unwrap_or_default().to_owned();
    Ok((line, data))
}

/// The server's key is remembered at the first connection; a different key
/// later (also another algorithm) refuses the connection.
struct Trust {
    host: String,
    port: u16,
    known_hosts: PathBuf,
    /// The key the server showed.
    seen: Arc<Mutex<Option<HostKey>>>,
}
impl russh::client::Handler for Trust {
    type Error = russh::Error;
    async fn check_server_key(
        &mut self,
        server: &russh::keys::PublicKeyOrCertificate,
    ) -> std::result::Result<bool, Self::Error> {
        use russh::keys::known_hosts::{known_host_keys_path, learn_known_hosts_path};
        let key = server.public_key();
        let known = known_host_keys_path(&self.host, self.port, &self.known_hosts)?;
        if known.is_empty() {
            learn_known_hosts_path(&self.host, self.port, &key, &self.known_hosts)?;
        }
        let trusted = known.is_empty() || known.iter().any(|(_, saved)| *saved == key);
        *self.seen.lock().unwrap() = Some(HostKey {
            fingerprint: key.fingerprint(HashAlg::Sha256).to_string(),
            changed: !trusted,
        });
        Ok(trusted)
    }
}

/// A direct TCP connection to the server's SSH, with what went wrong in the
/// user's words. It gives up soon: the proxy is tried next.
pub(crate) async fn dial(host: &str, port: u16) -> Result<TcpStream> {
    let addresses = tokio::net::lookup_host((host, port))
        .await
        .map_err(|_| err(format!("The name {host} is not found.")))?;
    let mut why = err(format!("{host} has no address."));
    for address in addresses {
        let connect = TcpStream::connect(address);
        why = match tokio::time::timeout(Duration::from_secs(8), connect).await {
            Ok(Ok(socket)) => return Ok(socket),
            Ok(Err(e)) if e.kind() == std::io::ErrorKind::ConnectionRefused => err(format!(
                "The server refuses connections on port {port}. Check the SSH port."
            )),
            Ok(Err(e)) => err(format!("Cannot connect to the server: {e}.")),
            Err(_) => err(format!(
                "The server does not answer on port {port}. Check the address and the SSH port."
            )),
        };
    }
    Err(why)
}

/// What a remote command printed, and its exit code unless the connection
/// ended first.
pub(crate) struct Output {
    pub code: Option<u32>,
    pub text: String,
}

#[derive(Clone, Copy)]
pub(crate) enum Auth<'a> {
    Password(&'a str),
    /// The first key the server accepts.
    Keys(&'a [PrivateKey]),
}

/// Why one way to the server did not work.
enum Attempt {
    /// The connection did not get to signing in: another way may work.
    Transport(Error),
    /// The server answered and refused.
    Final(Error),
}

/// How the work that needs root runs.
pub(crate) enum Sudo {
    Root,
    NoPassword,
    Password(String),
    /// sudo asks for a password the user did not give.
    Missing,
}

/// The error code of a server that refused every key offered.
pub(crate) const KEY_REFUSED: &str = "key-refused";

pub(crate) struct Ssh {
    session: russh::client::Handle<Trust>,
    /// The host the user entered: an address, or a name resolved where the
    /// connection was made.
    host: String,
    pub sudo: Sudo,
    /// Which of the `Auth::Keys` the server accepted.
    pub accepted: Option<usize>,
}
impl Ssh {
    /// Sign in directly or through the proxy, the way that worked last first.
    pub async fn open(cx: &Cx, host: &str, port: u16, login: &str, auth: Auth<'_>) -> Result<Self> {
        let host = host.trim();
        let address: Address = (host.to_owned(), port);
        let order = match cx.live(&ROUTES).get(&address) {
            Some(Route::Proxy) => [Route::Proxy, Route::Direct],
            _ => [Route::Direct, Route::Proxy],
        };
        let mut failed: Vec<(Route, Error)> = Vec::new();
        for route in order {
            match Self::open_by(cx, route, &address, login, auth).await {
                Ok(mut ssh) => {
                    cx.update_live(&ROUTES, |r| {
                        r.insert(address.clone(), route);
                    });
                    if ssh.sh("id -u").await?.trim() != "0" {
                        let free = ssh.run("sudo -n true", b"", |_| {}).await?;
                        ssh.sudo = match free.code {
                            Some(0) => Sudo::NoPassword,
                            _ => Sudo::Missing,
                        };
                    }
                    return Ok(ssh);
                }
                Err(Attempt::Final(e)) => return Err(e),
                Err(Attempt::Transport(e)) => failed.push((route, e)),
            }
        }
        let why = |route| {
            failed
                .iter()
                .find(|(r, _)| *r == route)
                .map(|(_, e)| e.message.clone())
        };
        let direct = why(Route::Direct).unwrap_or_default();
        bail!(
            "{direct} Through the proxy it fails too: {}",
            why(Route::Proxy).unwrap_or_default()
        )
    }
    async fn open_by(
        cx: &Cx,
        route: Route,
        (host, port): &Address,
        login: &str,
        auth: Auth<'_>,
    ) -> std::result::Result<Self, Attempt> {
        let port = *port;
        let socket = match route {
            Route::Direct => dial(host, port).await,
            Route::Proxy => cx.core().routed_tcp(host, port).await,
        }
        .map_err(Attempt::Transport)?;
        let seen = Arc::new(Mutex::new(None));
        let trust = Trust {
            host: host.clone(),
            port,
            known_hosts: cx.data_dir().join("known_hosts"),
            seen: seen.clone(),
        };
        let config = russh::client::Config {
            inactivity_timeout: Some(Duration::from_secs(1800)),
            ..Default::default()
        };
        let handshake = russh::client::connect_stream(config.into(), socket, trust);
        let handshake = tokio::time::timeout(Duration::from_secs(20), handshake).await;
        let key = seen.lock().unwrap().take();
        if let Some(key) = key.clone() {
            let address = (host.clone(), port);
            cx.update_live(&HOST_KEYS, |k| drop(k.insert(address, key)));
        }
        let mut session = match handshake {
            Ok(Ok(session)) => session,
            Ok(Err(russh::Error::UnknownKey)) => {
                let now = key.map(|k| k.fingerprint).unwrap_or_default();
                return Err(Attempt::Final(err(format!(
                    "The server's SSH key has changed since the last connection (now {now}). \
                     If the server was reinstalled, press Trust new key."
                ))));
            }
            // Cut off before the SSH greeting: often a blocked path.
            Ok(Err(e)) => {
                return Err(Attempt::Transport(err(format!(
                    "The SSH connection failed: {e}."
                ))));
            }
            Err(_) => return Err(Attempt::Transport(err("The SSH greeting timed out."))),
        };
        let signing_in = async {
            let login = login.trim();
            match auth {
                Auth::Password(password) => {
                    let accepted = session.authenticate_password(login, password).await;
                    if !accepted.map_err(err)?.success() {
                        bail!("The server refused the SSH login or password.");
                    }
                    Ok(None)
                }
                Auth::Keys(keys) => {
                    let hash = session
                        .best_supported_rsa_hash()
                        .await
                        .ok()
                        .flatten()
                        .flatten();
                    for (i, key) in keys.iter().enumerate() {
                        let key = PrivateKeyWithHashAlg::new(Arc::new(key.clone()), hash);
                        if session
                            .authenticate_publickey(login, key)
                            .await
                            .map_err(err)?
                            .success()
                        {
                            return Ok(Some(i));
                        }
                    }
                    Err(Error::new(KEY_REFUSED, "The server refused the SSH key."))
                }
            }
        };
        let accepted = tokio::time::timeout(Duration::from_secs(30), signing_in)
            .await
            .map_err(|_| Attempt::Final(err("Signing in over SSH timed out.")))?
            .map_err(Attempt::Final)?;
        Ok(Self {
            session,
            host: host.clone(),
            sudo: Sudo::Root,
            accepted,
        })
    }
    /// Sign in with homeport's key; `sudo` is the password for sudo, if needed.
    /// A password that worked is kept until homeport quits.
    pub async fn key(cx: &Cx, server: &Server, sudo: &str) -> Result<Self> {
        let keys = [key(cx)?];
        let ssh = Self::open(
            cx,
            &server.host,
            server.ssh_port,
            &server.ssh_login,
            Auth::Keys(&keys),
        )
        .await;
        let mut ssh = ssh.map_err(|e| match e.code.as_str() {
            KEY_REFUSED => err(
                "The server no longer accepts Homeport's key. Connect it again with its SSH password.",
            ),
            _ => e,
        })?;
        if matches!(ssh.sudo, Sudo::Missing) && !sudo.is_empty() {
            let line = format!("{sudo}\n");
            let tried = ssh.run("sudo -S -p '' true 2>/dev/null", line.as_bytes(), |_| {});
            let id = server.id;
            if tried.await?.code != Some(0) {
                cx.update_live(&SUDO, |s| drop(s.remove(&id)));
                bail!("The server refused the password for sudo.");
            }
            cx.update_live(&SUDO, |s| drop(s.insert(id, sudo.to_owned())));
            ssh.sudo = Sudo::Password(line);
        }
        Ok(ssh)
    }

    /// The server's own address: the one entered, or the one the server was
    /// reached at (its view of the connection, so neither a local DNS answer
    /// nor the proxy's Fake IP).
    pub async fn address(&self) -> Option<IpAddr> {
        if let Ok(ip) = self.host.trim_matches(['[', ']']).parse() {
            return Some(ip);
        }
        let seen = self.sh("printf '%s' \"$SSH_CONNECTION\"").await.ok()?;
        seen.split_whitespace().nth(2)?.parse().ok()
    }
    /// `command` run as root, with the input sudo needs; `None` when sudo
    /// needs a password that was not given.
    pub fn as_root(&self, command: &str) -> Option<(String, &[u8])> {
        match &self.sudo {
            Sudo::Root => Some((command.to_owned(), b"")),
            Sudo::NoPassword => Some((format!("sudo -n sh -c {}", quote(command)), b"")),
            Sudo::Password(line) => Some((
                format!("sudo -S -p '' sh -c {}", quote(command)),
                line.as_bytes(),
            )),
            Sudo::Missing => None,
        }
    }
    /// Run `command`, feeding it `input`; `line` sees every finished output line.
    pub async fn run(
        &self,
        command: &str,
        input: &[u8],
        mut line: impl FnMut(&str),
    ) -> Result<Output> {
        let mut channel = self.session.channel_open_session().await.map_err(err)?;
        channel.exec(true, command).await.map_err(err)?;
        if !input.is_empty() {
            channel.data(input).await.map_err(err)?;
        }
        channel.eof().await.map_err(err)?;
        let (mut text, mut code, mut seen) = (String::new(), None, 0);
        while let Some(message) = channel.wait().await {
            match message {
                russh::ChannelMsg::Data { data } | russh::ChannelMsg::ExtendedData { data, .. } => {
                    text.push_str(&String::from_utf8_lossy(&data));
                    while let Some(end) = text[seen..].find('\n') {
                        // A progress line redrawn with \r: its last state.
                        line(
                            text[seen..seen + end]
                                .rsplit('\r')
                                .next()
                                .unwrap_or_default(),
                        );
                        seen += end + 1;
                    }
                }
                russh::ChannelMsg::ExitStatus { exit_status } => code = Some(exit_status),
                _ => {}
            }
        }
        if seen < text.len() {
            line(text[seen..].rsplit('\r').next().unwrap_or_default());
        }
        Ok(Output { code, text })
    }
    /// Run a short command that must succeed.
    pub async fn sh(&self, command: &str) -> Result<String> {
        self.send(command, b"").await
    }
    async fn send(&self, command: &str, input: &[u8]) -> Result<String> {
        let run = self.run(command, input, |_| {});
        let out = tokio::time::timeout(Duration::from_secs(60), run)
            .await
            .map_err(|_| err("The server stopped answering."))??;
        if out.code != Some(0) {
            bail!("The server could not run `{command}`: {}", out.text.trim());
        }
        Ok(out.text)
    }
    /// `~/…` in the home folder of the SSH login (not root's when using sudo).
    pub async fn resolve(&self, directory: &str) -> Result<String> {
        match directory.strip_prefix('~') {
            Some(rest) => Ok(format!("{}{rest}", self.home().await?)),
            None => Ok(directory.to_owned()),
        }
    }
    /// The home folder of the SSH login: what the installer keeps on the
    /// server goes there.
    pub async fn home(&self) -> Result<String> {
        let home = self.sh("printf '%s' \"$HOME\"").await?;
        let home = home.trim().trim_end_matches('/');
        if !home.starts_with('/') || home.contains(['\'', '\n']) {
            bail!("The server did not tell the home folder of the SSH login.");
        }
        Ok(home.to_owned())
    }
    pub async fn upload(&self, path: &str, bytes: &[u8]) -> Result<()> {
        let command = format!("umask 077; cat > {}", quote(path));
        self.send(&command, bytes).await.map(drop)
    }
    /// The panel file, if homeport is installed.
    pub async fn panel(&self) -> Result<Option<Panel>> {
        let command = format!("cat ~/{PANEL_FILE} 2>/dev/null || true");
        Ok(Panel::parse(&self.sh(&command).await?))
    }
    /// A new temporary folder for the uploaded files.
    pub async fn stage(&self) -> Result<String> {
        let stage = self.sh("umask 077; mktemp -d /tmp/homeport-install.XXXXXX");
        Ok(stage.await?.trim().to_owned())
    }
    /// Run the uploaded `script` as root; `line` sees its output. Without an
    /// exit code (Stop, timeout, lost connection) the outcome on the server
    /// is unknown, and that is an error.
    pub async fn run_as_root(
        &self,
        cx: &Cx,
        script: &str,
        line: impl FnMut(&str),
    ) -> Result<Output> {
        let Some((command, password)) = self.as_root(&format!("sh {script}")) else {
            bail!("Enter the password for sudo.");
        };
        let run = self.run(&command, password, line);
        match tokio::time::timeout(Duration::from_secs(1800), cx.or_cancel(run)).await {
            Ok(Ok(Ok(out @ Output { code: Some(_), .. }))) => Ok(out),
            Ok(Err(cancelled)) => Err(cancelled),
            _ => bail!("The connection to the server was lost before the work was done."),
        }
    }
    /// Upload `body` as a script, run it as root with the progress shown and
    /// remove it again. A failure explains itself with `what`.
    pub async fn script(&self, progress: &Progress<'_>, what: &str, body: String) -> Result<()> {
        if matches!(self.sudo, Sudo::Missing) {
            bail!("Enter the password for sudo.");
        }
        let stage = self.stage().await?;
        let path = format!("{stage}/script.sh");
        let result = async {
            let body = format!("STAGE={}\n{body}", quote(&stage));
            self.upload(&path, body.as_bytes()).await?;
            progress.cx.checkpoint()?;
            let mut reason = None;
            let run = self.run_as_root(progress.cx, &path, |l| progress.line(l, &mut reason));
            let out = run.await?;
            if out.code != Some(0) {
                let why = reason.unwrap_or_else(|| last_lines(what, &out.text, progress.secrets));
                bail!("{why}");
            }
            Ok(())
        }
        .await;
        let _ = self.sh(&format!("rm -rf -- {}", quote(&stage))).await;
        result
    }
}

/// Take the key remembered for `address` out of homeport's `known_hosts`.
pub fn forget_host_key(cx: &Cx, (host, port): &Address) -> Result<()> {
    let path = cx.data_dir().join("known_hosts");
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Ok(());
    };
    let name = match port {
        22 => host.clone(),
        port => format!("[{host}]:{port}"),
    };
    let kept: String = (text.lines())
        .filter(|line| {
            !line
                .split(' ')
                .next()
                .unwrap_or_default()
                .split(',')
                .any(|n| n == name)
        })
        .map(|line| format!("{line}\n"))
        .collect();
    std::fs::write(&path, kept).map_err(err)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[cfg(unix)]
    fn shell_quoting_preserves_metacharacters() {
        let secret = "a' $(touch /tmp/not-created) $HOME \\ b";
        let output = std::process::Command::new("sh")
            .args(["-c", &format!("printf %s {}", quote(secret))])
            .output()
            .unwrap();
        assert_eq!(String::from_utf8(output.stdout).unwrap(), secret);
    }
}
