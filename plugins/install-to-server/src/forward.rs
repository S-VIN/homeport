//! A local port for each server that forwards to its SSH, so `ssh` in a
//! terminal reaches a server that cannot be reached directly: the way that
//! worked for homeport (direct or through the proxy). The ports listen on
//! 127.0.0.1 while homeport runs; adding or removing a server leaves the
//! other servers' open sessions alone.
use crate::{Address, FORWARDS, ROUTES, Route, SERVERS, ssh};
use homeport_kernel::prelude::*;
use std::{collections::HashMap, net::Ipv4Addr, time::Duration};
use tokio::{
    net::{TcpListener, TcpStream},
    task::{AbortHandle, JoinSet},
};

/// Follow the server list for the plugin's whole life.
pub async fn run(cx: Cx) -> Result<()> {
    // Dropped with the task: every forward and its connections end too.
    let mut forwards = JoinSet::new();
    let mut open: HashMap<Id, (Address, AbortHandle)> = HashMap::new();
    loop {
        let wanted: HashMap<Id, Address> = (cx.get(&SERVERS).iter())
            .map(|s| (s.id, (s.host.clone(), s.ssh_port)))
            .collect();
        let before = open.len();
        open.retain(|id, (address, task)| {
            let keep = wanted.get(id) == Some(address);
            if !keep {
                task.abort();
            }
            keep
        });
        let mut changed = open.len() != before;
        for (id, address) in wanted {
            if open.contains_key(&id) {
                continue;
            }
            changed = true;
            let Some(listener) = listen(id).await else {
                warn!("{}: no local port for SSH", address.0);
                continue;
            };
            let port = listener.local_addr().map(|a| a.port()).unwrap_or_default();
            let task = forwards.spawn(serve(cx.clone(), listener, address.clone()));
            open.insert(id, (address, task));
            cx.update_live(&FORWARDS, |f| {
                f.insert(id, port);
            });
        }
        if changed {
            cx.update_live(&FORWARDS, |f| f.retain(|id, _| open.contains_key(id)));
        }
        // Finished forwards are collected; the list is looked at again soon.
        tokio::select! {
            Some(_) = forwards.join_next(), if !forwards.is_empty() => {}
            _ = tokio::time::sleep(Duration::from_secs(1)) => {}
        }
    }
}

/// The same port for a server every time homeport runs, else any free one
/// (the copied command names it). Below the system's ephemeral ports.
async fn listen(id: Id) -> Option<TcpListener> {
    let bytes = id.0.as_bytes();
    let preferred = 10000 + u16::from_be_bytes([bytes[0], bytes[1]]) % 10000;
    match TcpListener::bind((Ipv4Addr::LOCALHOST, preferred)).await {
        Ok(listener) => Some(listener),
        Err(_) => TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.ok(),
    }
}

async fn serve(cx: Cx, listener: TcpListener, address: Address) {
    let mut connections = JoinSet::new();
    loop {
        tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok((local, _)) => drop(connections.spawn(relay(cx.clone(), local, address.clone()))),
                // Out of file handles, say: wait instead of spinning.
                Err(e) => {
                    debug!("{}: local SSH port: {e}", address.0);
                    tokio::time::sleep(Duration::from_millis(500)).await;
                }
            },
            Some(_) = connections.join_next(), if !connections.is_empty() => {}
        }
    }
}

/// One terminal session: the way that worked last, else directly, else
/// through the proxy.
async fn relay(cx: Cx, mut local: TcpStream, address: Address) {
    let (host, port) = (address.0.as_str(), address.1);
    let remote = match cx.live(&ROUTES).get(&address) {
        Some(Route::Proxy) => cx.core().routed_tcp(host, port).await,
        _ => match ssh::dial(host, port).await {
            Ok(socket) => Ok(socket),
            Err(_) => cx.core().routed_tcp(host, port).await,
        },
    };
    match remote {
        Ok(mut remote) => {
            let _ = tokio::io::copy_bidirectional(&mut local, &mut remote).await;
        }
        Err(e) => debug!("{host}: SSH from a terminal: {}", e.message),
    }
}
