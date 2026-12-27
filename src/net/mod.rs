#[cfg(target_os = "linux")]
pub(crate) mod guard;
pub(crate) mod probe;

use std::io;
use std::net::IpAddr;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::time::Duration;

use getifs::{Flags, InterfaceSnapshot, IpRoute};
use tokio::io::Interest;
use tokio::io::unix::AsyncFd;
use tokio::sync::watch;
use tokio::time::{interval, sleep};

pub(crate) async fn watch(tx: watch::Sender<bool>, boot: bool) -> io::Result<()> {
    let fd = unsafe { AsyncFd::register_with_interest(sock()?, Interest::READABLE) }
        .map_err(|err| err.into_parts().1)?;
    let mut prev = snap().await?;
    if boot && !prev.is_empty() {
        tx.send_replace(true);
    }
    let mut clk = interval(Duration::from_secs(2));
    let mut prev_gap = gap();
    loop {
        let wake = tokio::select! {
            err = recv(&fd) => {
                err?;
                false
            }
            _ = clk.tick() => {
                let gap = gap();
                let wake = gap.zip(prev_gap).is_some_and(|(new, old)| new - old > 1_000_000_000);
                prev_gap = gap;
                if !wake {
                    continue;
                }
                true
            }
        };
        sleep(Duration::from_millis(650)).await;
        for _ in 0..256 {
            match read(fd.get_ref()) {
                Ok(()) => {}
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => break,
                Err(err) => return Err(err),
            }
        }
        let cur = snap().await?;
        if wake || cur != prev {
            tx.send_replace(!cur.is_empty());
            prev = cur;
        }
    }
}

type sig = Vec<(IpRoute, Vec<IpAddr>)>;

async fn snap() -> io::Result<sig> {
    tokio::task::spawn_blocking(|| {
        let ifs = InterfaceSnapshot::capture()?;
        let routes = getifs::route_table_by_filter(IpRoute::is_default)?;
        let mut sig = Vec::new();
        for rt in routes {
            let Some(dev) = ifs
                .interfaces()
                .iter()
                .find(|dev| dev.index() == rt.index())
            else {
                continue;
            };
            if !dev.flags().contains(Flags::UP | Flags::RUNNING)
                || dev.flags().contains(Flags::LOOPBACK)
                || tun(dev.name())
            {
                continue;
            }
            let ipv4 = rt.destination().addr().is_ipv4();
            let mut addrs: Vec<_> = ifs
                .networks()
                .iter()
                .filter(|net| net.index() == rt.index())
                .map(|net| net.addr())
                .filter(|addr| addr.is_ipv4() == ipv4 && usable(*addr))
                .collect();
            if !addrs.is_empty() {
                addrs.sort_unstable();
                addrs.dedup();
                sig.push((rt, addrs));
            }
        }
        sig.sort_unstable();
        sig.dedup();
        Ok(sig)
    })
    .await
    .map_err(io::Error::other)?
}

fn tun(name: &str) -> bool {
    ["tun", "utun", "sing-box", "singbox", "alexandria-tun"]
        .iter()
        .any(|pfx| name.starts_with(pfx))
}

fn usable(addr: IpAddr) -> bool {
    !addr.is_unspecified()
        && !addr.is_loopback()
        && match addr {
            IpAddr::V4(addr) => !addr.is_link_local(),
            IpAddr::V6(addr) => !addr.is_unicast_link_local(),
        }
}

async fn recv(fd: &AsyncFd<OwnedFd>) -> io::Result<()> {
    loop {
        let mut ready = fd.readable().await?;
        if let Ok(res) = ready.try_io(|fd| read(fd.get_ref())) {
            return res;
        }
    }
}

fn read(fd: &OwnedFd) -> io::Result<()> {
    let mut buf = [0u8; 8192];
    match unsafe { libc::recv(fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len(), 0) } {
        n if n > 0 => Ok(()),
        0 => Err(io::ErrorKind::UnexpectedEof.into()),
        _ => {
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::ENOBUFS) || err.kind() == io::ErrorKind::Interrupted
            {
                Ok(())
            } else {
                Err(err)
            }
        }
    }
}

#[cfg(target_os = "linux")]
fn sock() -> io::Result<OwnedFd> {
    nl_sock(
        libc::NETLINK_ROUTE,
        (libc::RTMGRP_LINK
            | libc::RTMGRP_IPV4_IFADDR
            | libc::RTMGRP_IPV6_IFADDR
            | libc::RTMGRP_IPV4_ROUTE
            | libc::RTMGRP_IPV6_ROUTE) as u32,
    )
}

#[cfg(target_os = "linux")]
fn nl_sock(proto: i32, groups: u32) -> io::Result<OwnedFd> {
    let raw = unsafe {
        libc::socket(
            libc::AF_NETLINK,
            libc::SOCK_RAW | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC,
            proto,
        )
    };
    if raw < 0 {
        return Err(io::Error::last_os_error());
    }
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };
    let mut addr: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
    addr.nl_family = libc::AF_NETLINK as libc::sa_family_t;
    addr.nl_groups = groups;
    let rc = unsafe {
        libc::bind(
            raw,
            (&raw const addr).cast(),
            size_of::<libc::sockaddr_nl>() as libc::socklen_t,
        )
    };
    if rc < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(fd)
}

#[cfg(any(target_os = "macos", target_os = "freebsd"))]
fn sock() -> io::Result<OwnedFd> {
    let raw = unsafe { libc::socket(libc::AF_ROUTE, libc::SOCK_RAW, 0) };
    if raw < 0 {
        return Err(io::Error::last_os_error());
    }
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };
    if unsafe { libc::fcntl(raw, libc::F_SETFD, libc::FD_CLOEXEC) } < 0
        || unsafe { libc::fcntl(raw, libc::F_SETFL, libc::O_NONBLOCK) } < 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(fd)
}

fn gap() -> Option<i128> {
    #[cfg(target_os = "linux")]
    let clocks = (libc::CLOCK_BOOTTIME, libc::CLOCK_MONOTONIC);
    #[cfg(target_os = "macos")]
    let clocks = (libc::CLOCK_MONOTONIC_RAW, libc::CLOCK_UPTIME_RAW);
    #[cfg(target_os = "freebsd")]
    let clocks = (libc::CLOCK_REALTIME, libc::CLOCK_MONOTONIC);
    Some(ns(clocks.0)? - ns(clocks.1)?)
}

fn ns(id: libc::clockid_t) -> Option<i128> {
    let mut ts = std::mem::MaybeUninit::<libc::timespec>::uninit();
    if unsafe { libc::clock_gettime(id, ts.as_mut_ptr()) } != 0 {
        return None;
    }
    let ts = unsafe { ts.assume_init() };
    Some(i128::from(ts.tv_sec) * 1_000_000_000 + i128::from(ts.tv_nsec))
}
