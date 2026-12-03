//! Whether GitHub Releases has a newer Homeport. The app does not update
//! itself: Settings links to the release, and the user downloads it again.
//! Docker servers update their image instead (Install to server).
use crate::{Error, Kernel, Platform, Result};
use std::{sync::Arc, time::Duration};

pub use homeport_mihomo::{newer, version_of};

/// This build's version: `version` in the workspace Cargo.toml.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
const REPOSITORY: &str = env!("CARGO_PKG_REPOSITORY");
const EVERY: Duration = Duration::from_secs(24 * 60 * 60);

/// A published release newer than this build.
#[derive(Clone, Debug, PartialEq)]
pub struct Update {
    pub version: String,
    /// Its page in GitHub Releases.
    pub url: String,
}

/// Where the update check is, for Settings → About.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum UpdateCheck {
    /// Not checked yet (or the last scheduled check failed).
    #[default]
    Unknown,
    Checking,
    /// This build is the latest release.
    Latest,
    Available(Update),
    /// A check the user asked for failed: why.
    Failed(String),
}

/// The release a toast already announced: once per process, not per kernel restart.
static TOLD: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());

impl Kernel {
    pub fn update_check(&self) -> UpdateCheck {
        self.update.lock().unwrap().clone()
    }

    /// Whether this build checks for updates (Docker servers update their image).
    pub fn checks_updates() -> bool {
        !Platform::is_docker()
    }

    /// Check now, on the user's request: the result shows in Settings.
    pub fn check_updates(self: &Arc<Self>) {
        if !Self::checks_updates() || *self.update.lock().unwrap() == UpdateCheck::Checking {
            return;
        }
        let k = self.clone();
        tokio::spawn(async move { k.check(true).await });
    }

    /// Check at start, then every day.
    pub(crate) fn watch_updates(self: &Arc<Self>) {
        if !Self::checks_updates() {
            return;
        }
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(EVERY);
            loop {
                tick.tick().await;
                let Some(k) = weak.upgrade().filter(|k| !k.closed()) else {
                    return;
                };
                k.check(false).await;
            }
        });
    }

    /// One check; `asked`: by the user, who sees the result in Settings (a
    /// failed scheduled check only goes to the log).
    async fn check(&self, asked: bool) {
        let before = std::mem::replace(&mut *self.update.lock().unwrap(), UpdateCheck::Checking);
        self.repaint();
        let started = tokio::time::Instant::now();
        let result = self.latest().await;
        if asked {
            // A spinner that only blinks reads as nothing happened.
            tokio::time::sleep_until(started + Duration::from_millis(600)).await;
        }
        let state = match result {
            Ok(r) if newer(&r.version, VERSION) => {
                let mut told = TOLD.lock().unwrap();
                if *told != r.version {
                    told.clone_from(&r.version);
                    if !asked {
                        self.notify(
                            "Update available",
                            &format!(
                                "Homeport {} is available. Download it in Settings.",
                                r.version
                            ),
                        );
                    }
                }
                UpdateCheck::Available(r)
            }
            Ok(_) => UpdateCheck::Latest,
            Err(e) => {
                log::warn!("Update check failed: {e}");
                match before {
                    _ if asked => UpdateCheck::Failed(e.to_string()),
                    UpdateCheck::Checking => UpdateCheck::Unknown,
                    before => before,
                }
            }
        };
        *self.update.lock().unwrap() = state;
        self.repaint();
    }

    async fn latest(&self) -> Result<Update> {
        let api = format!(
            "{}/releases/latest",
            REPOSITORY.replacen("https://github.com/", "https://api.github.com/repos/", 1)
        );
        let api = api.as_str();
        let v = self
            .core_api()
            .direct_or_routed(|c| async move {
                c.get(api)
                    .header(reqwest::header::USER_AGENT, "homeport")
                    .timeout(Duration::from_secs(20))
                    .send()
                    .await
                    .and_then(|r| r.error_for_status())
                    .map_err(|e| Error::msg(format!("Cannot reach GitHub: {e}")))?
                    .json::<serde_json::Value>()
                    .await
                    .map_err(|e| Error::msg(format!("Unexpected answer from GitHub: {e}")))
            })
            .await?;
        let tag = v["tag_name"]
            .as_str()
            .ok_or_else(|| Error::msg("GitHub returned no release."))?;
        Ok(Update {
            version: tag.trim_start_matches('v').to_owned(),
            url: v["html_url"]
                .as_str()
                .map_or_else(|| format!("{REPOSITORY}/releases/latest"), str::to_owned),
        })
    }
}
