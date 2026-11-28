//! # second-proxy
//! A second local proxy (mihomo `mixed`) that does not share anything with the
//! main connection: its own subscription, its own selected server and its own
//! routing rules. The listener uses its own rule list (`Fragment::listener_rules`),
//! so neither Routing nor other plugins' rules touch its traffic, and its
//! rules never touch theirs.
//!
//! Only the basics: one subscription loaded directly (no retry through a
//! server), manual choice of a server (no auto select), a delay test, and
//! rules by domain, IP or everything.
use homeport_kernel::{
    mihomo::{self, Listener, ListenerKind},
    prelude::*,
};
use plugin_routing as routing;
use plugin_servers as servers;
use plugin_subscriptions as subscriptions;
use std::{collections::HashMap, sync::Arc};

mod ui;

pub static PLUGIN: Plugin = Plugin {
    id: "second-proxy",
    name: "Second proxy",
    description: "A second local proxy with its own subscription, server and routing, separate from the main connection.",
    requires: &[&servers::PLUGIN, &subscriptions::PLUGIN, &routing::PLUGIN],
    migrations: homeport_kernel::migrations!(),
    setup,
    ..Plugin::DEFAULT
};

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Settings {
    pub enabled: bool,
    pub port: u16,
    /// Subscription URL or a direct link.
    pub subscription: String,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: true,
            port: 20809,
            subscription: String::new(),
        }
    }
}

/// The servers of the last load and how it went.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Loaded {
    pub servers: Vec<servers::Proxy>,
    /// Unix seconds of the last successful load.
    pub updated: Option<u64>,
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize, Table)]
#[table(name = "second_proxy_rules")]
pub struct Rule {
    pub id: Id,
    pub pattern: String,
    pub action: routing::Route,
}

pub static SETTINGS: State<Settings> = State::new("second-proxy.settings");
pub static LOADED: State<Loaded> = State::new("second-proxy.servers");
/// Name of the selected server.
pub static SELECTED: State<Option<String>> = State::new("second-proxy.selected");
pub static RULES: State<Vec<Rule>> = State::new("second-proxy.rules");
/// Server name → delay in ms, or why the test failed.
pub static DELAYS: Live<HashMap<String, std::result::Result<u32, String>>> =
    Live::new("second-proxy.delays");

/// Load the subscription again (job "Refresh servers").
pub struct Refresh;
impl Op for Refresh {
    type Reply = ();
    fn job(&self) -> Option<JobSpec> {
        Some(JobSpec::new("Refresh servers").page(&PLUGIN).latest())
    }
}
/// Send the proxy's traffic through this server (`None`: block it).
pub struct Select(pub Option<String>);
impl Op for Select {
    type Reply = ();
    const SAVES: bool = true;
}
/// Delay test of every server (job "Test servers").
pub struct TestAll;
impl Op for TestAll {
    type Reply = ();
    fn job(&self) -> Option<JobSpec> {
        Some(JobSpec::new("Test servers").page(&PLUGIN).latest())
    }
}

/// Names in mihomo. The listener has no label: it is not an inbound for Routing.
const LISTENER: &str = "second-proxy";
const GROUP: &str = "second-proxy-main";
fn proxy_name(i: usize) -> String {
    format!("second-proxy-s{i}")
}
const TEST_TIMEOUT_MS: u32 = 3000;
const TEST_PARALLEL: usize = 16;

/// Why the port is not running (from the last core apply).
pub fn listener_error(status: &homeport_kernel::core::CoreStatus) -> Option<String> {
    status.listener_errors.get(LISTENER).cloned()
}

fn setup(p: &mut Setup) -> Result<()> {
    p.editable_setting(&SETTINGS);
    p.setting(&LOADED);
    p.setting(&SELECTED);
    p.list(&RULES)
        .validate(|_, rule, _, others| validate(rule, others));
    p.wrap(above_catch_all);
    p.live(&DELAYS, HashMap::new);
    p.handle(refresh);
    p.handle(select);
    p.handle(test_all);
    p.on(|cx: Cx, _: Started| async move {
        if !cx.get(&SETTINGS).subscription.trim().is_empty() {
            cx.spawn(Refresh)?;
        }
        Ok(())
    });
    p.watch(
        |s| s.get(&SETTINGS).subscription.trim().to_owned(),
        |cx: Cx, _| async move { cx.spawn(Refresh).map(drop) },
    )
    .latest();
    p.every(
        "refresh",
        |s| {
            (!s.get(&SETTINGS).subscription.trim().is_empty())
                .then(|| std::time::Duration::from_secs(86_400))
        },
        || Refresh,
    );
    p.core(fragment);
    ui::register(p);
    Ok(())
}

async fn refresh(cx: Cx, _: Refresh) -> Result<()> {
    let input = cx.input(|s| Some(s.get(&SETTINGS).subscription.trim().to_owned()));
    let url = input.value().cloned().unwrap_or_default();
    let result = if url.is_empty() {
        Ok(Vec::new())
    } else {
        load(&cx, &url).await
    };
    if result.as_ref().is_err_and(|e| e.cancelled()) {
        return result.map(drop);
    }
    let outcome = result.as_ref().map_err(|e| e.message.clone()).cloned();
    let count = cx
        .write(move |w| {
            input.check(w)?;
            let mut loaded = (*w.get(&LOADED)).clone();
            match outcome {
                Ok(list) => {
                    let selected = (*w.get(&SELECTED)).clone();
                    if selected.is_some_and(|n| !list.iter().any(|s| s.name == n)) {
                        w.set(&SELECTED, None);
                    }
                    loaded.updated = (!list.is_empty()).then(now);
                    loaded.servers = list;
                    loaded.error = None;
                }
                Err(e) => loaded.error = Some(e),
            }
            let count = loaded.servers.len();
            w.set(&LOADED, loaded);
            Ok(count)
        })
        .await?;
    result?;
    cx.set_live(&DELAYS, HashMap::new());
    if !url.is_empty() {
        cx.summary(kit::plural(count, "server", "servers"));
    }
    // Fresh servers get their delays right away.
    if count > 0 && cx.get(&SETTINGS).enabled && cx.core().status().running() {
        cx.spawn(TestAll)?;
    }
    Ok(())
}

/// Download (directly, then through the active connection) and read the
/// document with the formats Subscriptions knows.
async fn load(cx: &Cx, url: &str) -> Result<Vec<servers::Proxy>> {
    let body = if url.starts_with("http://") || url.starts_with("https://") {
        let device = cx.live(&subscriptions::DEVICE_ID);
        let device = device.as_str();
        let core = cx.core();
        let get = core
            .direct_or_routed(|c| async move { subscriptions::http_get(&c, url, device).await });
        cx.or_cancel(get).await??.body
    } else {
        url.to_owned()
    };
    if body.trim().trim_start_matches('\u{feff}').trim().is_empty() {
        bail!("The subscription has no servers.");
    }
    let parsed = cx
        .call(subscriptions::Parse {
            source: Id::random(),
            body,
        })
        .await?;
    if parsed.proxies.is_empty() {
        bail!("The subscription has no servers.");
    }
    Ok(parsed.proxies)
}

async fn select(cx: Cx, Select(name): Select) -> Result<()> {
    let to = name.clone();
    cx.write(move |w| {
        if let Some(n) = &to
            && !w.get(&LOADED).servers.iter().any(|s| s.name == *n)
        {
            bail!("Server no longer exists.");
        }
        w.set(&SELECTED, to);
        Ok(())
    })
    .await?;
    match name {
        Some(n) => info!("Connected to {n}"),
        None => info!("Disconnected"),
    }
    Ok(())
}

/// One delay test per server through mihomo, a few at a time.
async fn test_all(cx: Cx, _: TestAll) -> Result<()> {
    if !cx.core().status().running() {
        bail!("Mihomo is offline. Restart the core first.");
    }
    let snap = cx.snapshot();
    if !snap.get(&SETTINGS).enabled {
        bail!("Turn the proxy on first.");
    }
    let names: Vec<String> = snap
        .get(&LOADED)
        .servers
        .iter()
        .map(|s| s.name.clone())
        .collect();
    cx.set_live(&DELAYS, HashMap::new());
    let total = Some(names.len() as u64);
    let limit = Arc::new(tokio::sync::Semaphore::new(TEST_PARALLEL));
    let mut tests = tokio::task::JoinSet::new();
    for (i, name) in names.into_iter().enumerate() {
        let (cx, limit) = (cx.clone(), limit.clone());
        tests.spawn(async move {
            let _permit = limit.acquire_owned().await;
            let delay = cx
                .core()
                .delay(&proxy_name(i), mihomo::PROBE_URL, TEST_TIMEOUT_MS)
                .await
                .map_err(|e| e.message);
            (name, delay)
        });
    }
    let (mut done, mut passed) = (0, 0);
    while let Some(next) = cx.or_cancel(tests.join_next()).await? {
        let Ok((name, delay)) = next else { continue };
        done += 1;
        passed += usize::from(delay.is_ok());
        cx.update_live(&DELAYS, |m| {
            // Equal names: the first server's result counts.
            m.entry(name).or_insert(delay);
        });
        cx.progress(done, total);
    }
    cx.summary(format!("{passed} of {done} servers respond"));
    Ok(())
}

/// Rules of this proxy: a domain pattern, an IP or network, or `*`.
fn validate(rule: &mut Rule, others: &[Rule]) -> Result<()> {
    let p = rule.pattern.trim();
    if routing::geo(p).is_some()
        || ["app:", "inbound:", "geoip:", "geosite:"]
            .iter()
            .any(|k| p.starts_with(k))
    {
        bail!("Enter a domain pattern, IP address or CIDR network.");
    }
    let (pattern, network) = routing::rule_pattern(p)?;
    let clash = others.iter().any(|r| {
        r.pattern == pattern
            || network.is_some()
                && routing::rule_pattern(&r.pattern).ok().and_then(|(_, n)| n) == network
    });
    if clash {
        bail!("Routing pattern already exists.");
    }
    rule.pattern = pattern;
    Ok(())
}

/// A new rule goes above the catch-all `*`: below it, nothing would reach it.
async fn above_catch_all(cx: Cx, mut op: Add<Rule>, next: Next<Add<Rule>>) -> Result<Id> {
    if op.at.is_none() && op.item.pattern.trim() != "*" {
        op.at = cx.get(&RULES).iter().position(|r| r.pattern.trim() == "*");
    }
    next.run(&cx, op).await
}

/// The listener, every server (for the tests), the group of the selected one
/// and the listener's own rules: the user's in order, then the rest via the
/// selected server.
fn fragment(snap: &Snapshot) -> Fragment {
    let settings = snap.get(&SETTINGS);
    if !settings.enabled {
        return Fragment::default();
    }
    let loaded = snap.get(&LOADED);
    let selected = (*snap.get(&SELECTED)).clone();
    let mut labels = Vec::new();
    let proxies: Vec<mihomo::Proxy> = (loaded.servers.iter().enumerate())
        .map(|(i, s)| {
            labels.push((proxy_name(i), s.name.clone()));
            mihomo::Proxy {
                name: proxy_name(i),
                protocol: s.protocol.to_string(),
                server: s.server.clone(),
                port: s.port,
                options: s.options.clone(),
                dialer: None,
            }
        })
        .collect();
    let chosen = selected
        .and_then(|n| loaded.servers.iter().position(|s| s.name == n))
        .map(|i| Target::Proxy(proxy_name(i)));
    let group = mihomo::Group {
        name: GROUP.into(),
        kind: mihomo::GroupKind::Select,
        members: proxies
            .iter()
            .map(|p| Target::Proxy(p.name.clone()))
            .collect(),
        selected: chosen,
    };
    labels.push((GROUP.into(), "Second proxy".into()));
    let via = Target::Group(GROUP.into());
    let mut rules = Vec::new();
    for r in snap.get(&RULES).iter() {
        let rule = routing::Rule {
            id: r.id,
            pattern: r.pattern.clone(),
            action: r.action,
        };
        let Ok(core) = routing::core_rule(&rule, &via) else {
            continue;
        };
        if r.pattern != "*" {
            labels.push((core.reported(), r.pattern.clone()));
        }
        rules.push(core);
    }
    rules.push(CoreRule::Match(via));
    Fragment {
        proxies,
        groups: vec![group],
        listeners: vec![Listener {
            name: LISTENER.into(),
            kind: ListenerKind::Mixed,
            listen: [127, 0, 0, 1].into(),
            port: settings.port,
            udp: true,
            users: vec![],
            optional: true,
        }],
        listener_rules: vec![(LISTENER.into(), rules)],
        labels,
        ..Fragment::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rules_are_domains_networks_or_everything() {
        let rule = |pattern: &str| Rule {
            id: Id::random(),
            pattern: pattern.into(),
            action: routing::Route::Direct,
        };
        for bad in [
            "geoip:ru",
            "geosite:youtube",
            "app:Telegram",
            "inbound:vless",
        ] {
            assert!(validate(&mut rule(bad), &[]).is_err(), "{bad}");
        }
        let mut r = rule("**.Example.ORG");
        validate(&mut r, &[]).unwrap();
        assert_eq!(r.pattern, "*.example.org");
        assert!(validate(&mut rule("*.example.org"), &[r]).is_err());
        validate(&mut rule("10.0.0.0/8"), &[]).unwrap();
        validate(&mut rule("*"), &[]).unwrap();
    }
}
