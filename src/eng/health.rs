use std::net::Ipv4Addr;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::task::JoinSet;
use tokio::time::timeout;
use tokio_native_tls::{TlsConnector, native_tls};

use super::bind;

const targets: [([u8; 4], &str); 3] = [
    ([1, 1, 1, 1], "cloudflare-dns.com"),
    ([8, 8, 8, 8], "dns.google"),
    ([9, 9, 9, 9], "dns.quad9.net"),
];

pub(super) async fn healthy(socks: u16, tun: bool) -> bool {
    check(socks, tun, Duration::from_secs(8)).await
}

#[cfg(target_os = "linux")]
pub(crate) async fn vpn_ok(socks: u16) -> bool {
    check(socks, false, Duration::from_millis(1300)).await
}

#[cfg(target_os = "linux")]
pub(crate) async fn vpn_start(socks: u16) -> bool {
    healthy(socks, false).await
}

async fn check(socks: u16, tun: bool, dur: Duration) -> bool {
    let Ok(tls) = native_tls::TlsConnector::new() else {
        return false;
    };
    let tls = TlsConnector::from(tls);
    let mut jobs = JoinSet::new();
    for (ip, host) in targets {
        let tls = tls.clone();
        jobs.spawn(async move {
            timeout(dur, async {
                let io = socks_conn(socks, ip).await?;
                tls.connect(host, io).await.ok()?;
                if tun {
                    let io = TcpStream::connect((Ipv4Addr::from(ip), 443)).await.ok()?;
                    tls.connect(host, io).await.ok()?;
                }
                Some(())
            })
            .await
            .ok()
            .flatten()
            .is_some()
        });
    }
    while let Some(out) = jobs.join_next().await {
        if matches!(out, Ok(true)) {
            return true;
        }
    }
    false
}

async fn socks_conn(port: u16, ip: [u8; 4]) -> Option<TcpStream> {
    let mut io = TcpStream::connect((bind, port)).await.ok()?;
    io.write_all(&[5, 1, 0]).await.ok()?;
    let mut reply = [0; 2];
    io.read_exact(&mut reply).await.ok()?;
    if reply != [5, 0] {
        return None;
    }
    io.write_all(&[5, 1, 0, 1, ip[0], ip[1], ip[2], ip[3], 1, 187])
        .await
        .ok()?;
    let mut hdr = [0; 4];
    io.read_exact(&mut hdr).await.ok()?;
    if hdr[..3] != [5, 0, 0] {
        return None;
    }
    let len = match hdr[3] {
        1 => 4,
        4 => 16,
        3 => io.read_u8().await.ok()? as usize,
        _ => return None,
    };
    let mut addr = [0; 257];
    io.read_exact(&mut addr[..len + 2]).await.ok()?;
    Some(io)
}
