pub mod conf;
#[cfg(target_os = "freebsd")]
mod fbsd;
mod health;
#[cfg(target_os = "linux")]
mod mark;
mod metrics;
mod prep;

use std::io;
use std::net::{Ipv4Addr, TcpListener};
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::process::{Child, Command};
use tokio::sync::{Mutex, watch};
use tokio::task::JoinHandle;
use tokio::time::{sleep, timeout};

use crate::diag::{ring, src};

use health::healthy;
#[cfg(target_os = "linux")]
pub(crate) use health::{vpn_ok, vpn_start};
pub(crate) use metrics::meter;
pub(crate) use prep::spec;

const bind: Ipv4Addr = Ipv4Addr::LOCALHOST;
const tun_tmo: Duration = Duration::from_secs(8);

#[derive(Default)]
pub(crate) struct sess {
    procs: Vec<proc>,
}

impl sess {
    pub async fn start(&mut self, spec: &spec, logs: &Arc<Mutex<ring>>) -> Result<(), String> {
        for port in std::iter::once(spec.socks)
            .chain(spec.http)
            .chain(spec.metrics)
            .chain(spec.probe)
        {
            TcpListener::bind((bind, port)).map_err(|err| format!("port {port}: {err}"))?;
        }
        #[cfg(target_os = "linux")]
        if spec.guarded && spec.tun.is_some() {
            TcpListener::bind((std::net::Ipv6Addr::LOCALHOST, spec.socks))
                .map_err(|err| format!("SOCKS [::1]:{}: {err}", spec.socks))?;
        }
        let mut cmd = if cfg!(target_os = "freebsd") && spec.tun.is_some() {
            let mut cmd = Command::new("/usr/sbin/setfib");
            cmd.arg("1").arg(&spec.bin);
            cmd
        } else {
            Command::new(&spec.bin)
        };
        cmd.args(["run", "-c", "stdin:"])
            .env(
                "XRAY_LOCATION_ASSET",
                spec.bin.parent().unwrap_or(Path::new("/")),
            )
            .stdin(Stdio::piped());
        if root() {
            let (uid, gid) = nobody().ok_or("cannot find the nobody account for Xray")?;
            #[cfg(target_os = "linux")]
            if spec.mark {
                mark::child(&mut cmd, uid, gid);
            } else {
                cmd.uid(uid).gid(gid);
            }
            #[cfg(not(target_os = "linux"))]
            cmd.uid(uid).gid(gid);
        }
        self.procs
            .push(proc::start(cmd, src::xray, logs, false).map_err(|err| format!("xray: {err}"))?);
        let xr = self.procs.last_mut().expect("Xray started");
        let mut stdin = xr.child.stdin.take().ok_or("cannot open Xray stdin")?;
        timeout(Duration::from_secs(3), stdin.write_all(&spec.cfg))
            .await
            .map_err(|_| "timed out writing Xray config")?
            .map_err(|err| format!("write Xray config: {err}"))?;
        drop(stdin);
        self.ready(spec.socks).await?;
        if let Some(tun) = &spec.tun {
            let mut cmd = Command::new(&tun.bin);
            cmd.args(["run", "-c"])
                .arg(tun.cfg.path())
                .stdin(Stdio::null());
            #[cfg(target_os = "freebsd")]
            if fbsd::if_idx(&tun.name) != 0 {
                return Err(format!(
                    "TUN interface {} is already in use",
                    tun.name.to_string_lossy()
                ));
            }
            #[cfg(target_os = "freebsd")]
            let fib = fbsd::fib::fib::save(&tun.name, logs).await?;
            let src = if cfg!(target_os = "freebsd") {
                cmd.env(
                    "XRAY_LOCATION_ASSET",
                    spec.bin.parent().unwrap_or(Path::new("/")),
                );
                src::xray
            } else {
                src::sbox
            };
            let p = proc::start(cmd, src, logs, cfg!(target_os = "freebsd"))
                .map_err(|err| format!("{} TUN: {err}", src.txt()))?;
            self.procs.push(p);
            #[cfg(target_os = "freebsd")]
            {
                self.procs.last_mut().expect("Xray TUN started").fib = Some(fib);
                self.ready_tun(tun).await?;
            }
            sleep(Duration::from_millis(500)).await;
        }
        self.check()?;
        if !spec.guarded && !healthy(spec.socks, spec.tun.is_some()).await {
            self.check()?;
            return Err("connection check failed".to_owned());
        }
        self.check()
    }

    async fn ready(&mut self, socks: u16) -> Result<(), String> {
        let end = Instant::now() + Duration::from_secs(3);
        loop {
            self.check()?;
            if timeout(
                Duration::from_millis(100),
                TcpStream::connect((bind, socks)),
            )
            .await
            .is_ok_and(|res| res.is_ok())
            {
                return Ok(());
            }
            if Instant::now() >= end {
                return Err("Xray did not open its SOCKS port".to_owned());
            }
            sleep(Duration::from_millis(100)).await;
        }
    }

    #[cfg(target_os = "freebsd")]
    async fn ready_tun(&mut self, tun: &prep::tun_spec) -> Result<(), String> {
        let end = Instant::now() + tun_tmo;
        loop {
            self.check()?;
            let ready = self
                .procs
                .last()
                .and_then(|p| p.tun.as_ref())
                .is_some_and(|rx| *rx.borrow());
            if ready
                && fbsd::routed(&tun.name, &tun.nets).map_err(|err| format!("TUN route: {err}"))?
            {
                return Ok(());
            }
            if Instant::now() >= end {
                return Err("Xray did not install its TUN routes".to_owned());
            }
            sleep(Duration::from_millis(100)).await;
        }
    }

    pub fn check(&mut self) -> Result<(), String> {
        for p in &mut self.procs {
            match p.child.try_wait() {
                Ok(Some(out)) => return Err(format!("{} exited ({out})", p.src.txt())),
                Err(err) => return Err(format!("{}: {err}", p.src.txt())),
                Ok(None) => {}
            }
        }
        Ok(())
    }

    pub async fn stop(&mut self) {
        while let Some(p) = self.procs.last_mut() {
            let dur = if let Some(mut rx) = p.tun.take() {
                let ready = async {
                    if rx.wait_for(|&ok| ok).await.is_ok() {
                        sleep(Duration::from_millis(250)).await;
                    }
                };
                tokio::select! {
                    _ = p.child.wait() => {}
                    _ = timeout(tun_tmo, ready) => {}
                }
                Duration::from_secs(5)
            } else {
                Duration::from_secs(2)
            };
            stop_child(&mut p.child, dur).await;
            #[cfg(target_os = "freebsd")]
            if let Some(fib) = p.fib.take() {
                fib.clean().await;
            }
            while let Some(task) = p.logs.pop() {
                task.abort();
                let _ = task.await;
            }
            self.procs.pop();
        }
    }
}

struct proc {
    child: Child,
    src: src,
    logs: Vec<JoinHandle<()>>,
    tun: Option<watch::Receiver<bool>>,
    #[cfg(target_os = "freebsd")]
    fib: Option<fbsd::fib::fib>,
}

impl proc {
    fn start(mut cmd: Command, src: src, logs: &Arc<Mutex<ring>>, tun: bool) -> io::Result<Self> {
        let mut child = cmd
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        let mut tasks = Vec::new();
        let (tx, rx) = if tun {
            let (tx, rx) = watch::channel(false);
            (Some(tx), Some(rx))
        } else {
            (None, None)
        };
        if let Some(out) = child.stdout.take() {
            tasks.push(tokio::spawn(read_log(
                out,
                src,
                Arc::clone(logs),
                tx.clone(),
            )));
        }
        if let Some(out) = child.stderr.take() {
            tasks.push(tokio::spawn(read_log(out, src, Arc::clone(logs), tx)));
        }
        Ok(Self {
            child,
            src,
            logs: tasks,
            tun: rx,
            #[cfg(target_os = "freebsd")]
            fib: None,
        })
    }
}

async fn read_log(
    out: impl AsyncRead + Unpin,
    src: src,
    logs: Arc<Mutex<ring>>,
    tun: Option<watch::Sender<bool>>,
) {
    let mut rd = BufReader::new(out);
    let mut buf = Vec::new();
    while let Ok(n) = (&mut rd).take(16 << 10).read_until(b'\n', &mut buf).await {
        if n == 0 {
            break;
        }
        let ln = String::from_utf8_lossy(&buf);
        if let Some(tx) = &tun
            && ln.contains("core: Xray ")
            && ln.trim_end().ends_with(" started")
        {
            let _ = tx.send(true);
        }
        logs.lock().await.core(src, &ln);
        buf.clear();
    }
}

async fn stop_child(child: &mut Child, dur: Duration) {
    if let Some(pid) = child.id() {
        unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) };
        if timeout(dur, child.wait()).await.is_err() {
            let _ = child.kill().await;
        }
    }
}

fn root() -> bool {
    unsafe { libc::geteuid() == 0 }
}

pub(crate) fn nobody() -> Option<(u32, u32)> {
    let mut usr = std::mem::MaybeUninit::<libc::passwd>::uninit();
    let mut buf = vec![0; 16 << 10];
    let mut res = std::ptr::null_mut();
    let code = unsafe {
        libc::getpwnam_r(
            c"nobody".as_ptr(),
            usr.as_mut_ptr(),
            buf.as_mut_ptr(),
            buf.len(),
            &mut res,
        )
    };
    if code != 0 || res.is_null() {
        return None;
    }
    let usr = unsafe { usr.assume_init() };
    Some((usr.pw_uid, usr.pw_gid))
}
