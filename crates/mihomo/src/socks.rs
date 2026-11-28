//! SOCKS5 to the core's own listeners: the sign-in the app uses on them, the
//! greeting, and TCP connections through the routed listener.
use std::{io, net::Ipv4Addr, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    time::timeout,
};

/// The user name of the app's own listeners (checks and routed); the
/// password changes with every core process.
pub const USER: &str = "check";

/// How long reaching a server through the core may take before giving up.
const CONNECT: Duration = Duration::from_secs(20);

/// Offer one sign-in method; true when the listener accepts it.
pub(crate) async fn greet(s: &mut TcpStream, method: u8) -> io::Result<bool> {
    s.write_all(&[5, 1, method]).await?;
    let mut reply = [0; 2];
    s.read_exact(&mut reply).await?;
    Ok(reply == [5, method])
}

/// A local SOCKS5 listener of the core with its sign-in.
#[derive(Clone)]
pub struct Socks {
    pub(crate) port: u16,
    pub(crate) password: String,
}
impl Socks {
    /// A TCP connection to `host:port` through the listener; the core
    /// resolves `host`. Gives up after 20 seconds.
    pub async fn connect(&self, host: &str, port: u16) -> io::Result<TcpStream> {
        timeout(CONNECT, self.dial(host, port))
            .await
            .unwrap_or_else(|_| {
                Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "The proxy did not reach the server in time.",
                ))
            })
    }
    async fn dial(&self, host: &str, port: u16) -> io::Result<TcpStream> {
        let fail = |what: &str| io::Error::new(io::ErrorKind::ConnectionRefused, what.to_owned());
        let (user, password, host) = (USER.as_bytes(), self.password.as_bytes(), host.as_bytes());
        if host.len() > 255 || password.len() > 255 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "The address is too long.",
            ));
        }
        let mut s = TcpStream::connect((Ipv4Addr::LOCALHOST, self.port)).await?;
        if !greet(&mut s, 2).await? {
            return Err(fail("The proxy refused the sign-in method."));
        }
        let mut auth = vec![1, user.len() as u8];
        auth.extend_from_slice(user);
        auth.push(password.len() as u8);
        auth.extend_from_slice(password);
        s.write_all(&auth).await?;
        let mut reply = [0; 2];
        s.read_exact(&mut reply).await?;
        if reply[1] != 0 {
            return Err(fail("The proxy refused the sign-in."));
        }
        let mut request = vec![5, 1, 0, 3, host.len() as u8];
        request.extend_from_slice(host);
        request.extend_from_slice(&port.to_be_bytes());
        s.write_all(&request).await?;
        let mut head = [0; 4];
        s.read_exact(&mut head).await?;
        if head[1] != 0 {
            return Err(fail(refusal(head[1])));
        }
        // The bound address that follows: IPv4, a name or IPv6, then the port.
        let len = match head[3] {
            1 => 4,
            4 => 16,
            3 => usize::from(s.read_u8().await?),
            _ => return Err(fail("The proxy answered in an unknown way.")),
        };
        let mut rest = vec![0; len + 2];
        s.read_exact(&mut rest).await?;
        Ok(s)
    }
}

/// Why the proxy did not connect, by its SOCKS5 reply code.
fn refusal(code: u8) -> &'static str {
    match code {
        2 => "The routing rules block this address.",
        3 => "The proxy has no network to the server.",
        4 => "The proxy cannot reach the server.",
        5 => "The server refused the connection through the proxy.",
        6 => "The connection through the proxy timed out.",
        _ => "The proxy could not reach the server.",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn socks_signs_in_and_connects_by_name() {
        let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.unwrap();
            let mut buf = [0; 3];
            s.read_exact(&mut buf).await.unwrap();
            assert_eq!(buf, [5, 1, 2]);
            s.write_all(&[5, 2]).await.unwrap();
            let mut auth = [0; 2 + 5 + 1 + 6];
            s.read_exact(&mut auth).await.unwrap();
            assert_eq!(&auth, b"\x01\x05check\x06secret");
            s.write_all(&[1, 0]).await.unwrap();
            let mut request = [0; 5 + 7 + 2];
            s.read_exact(&mut request).await.unwrap();
            assert_eq!(&request, b"\x05\x01\x00\x03\x07example\x00\x16");
            s.write_all(&[5, 0, 0, 1, 127, 0, 0, 1, 0, 0])
                .await
                .unwrap();
            s.write_all(b"SSH-2.0").await.unwrap();
        });
        let socks = Socks {
            port,
            password: "secret".into(),
        };
        let mut stream = socks.connect("example", 22).await.unwrap();
        let mut banner = [0; 7];
        stream.read_exact(&mut banner).await.unwrap();
        assert_eq!(&banner, b"SSH-2.0");
        server.await.unwrap();
    }
}
