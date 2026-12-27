mod conn;
mod last;
mod subs;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use tokio::sync::{Mutex, watch};

use crate::cfg::cfg;
use crate::diag::{lvl, ring, src};
use crate::eng;
use crate::ipc::{dirs, req, resp, stat};
use crate::sub::cache as sub_cache;

use self::last::{cur, sid};

pub(super) struct state {
    dirs: dirs,
    wr: Mutex<()>,
    logs: Arc<Mutex<ring>>,
    cancel: watch::Sender<()>,
    link: Mutex<link>,
    status: Mutex<(stat, Option<sid>)>,
    closed: AtomicBool,
    want: Mutex<Option<String>>,
    guarded: bool,
}

#[derive(Default)]
struct link {
    sess: eng::sess,
    metrics: Option<eng::meter>,
    #[cfg(target_os = "linux")]
    health: Option<health>,
    #[cfg(target_os = "linux")]
    retry: Option<std::time::Instant>,
    #[cfg(target_os = "linux")]
    attempt: usize,
}

#[cfg(target_os = "linux")]
struct health {
    socks: u16,
    idx: Option<u32>,
    direct: bool,
    fail: u8,
    next: std::time::Instant,
}

impl link {
    async fn stop(&mut self, guarded: bool) -> Result<(), String> {
        #[cfg(target_os = "linux")]
        let res = if guarded {
            self.health = None;
            crate::net::guard::block().map_err(|err| err.to_string())
        } else {
            Ok(())
        };
        #[cfg(not(target_os = "linux"))]
        let res = {
            let _ = guarded;
            Ok(())
        };
        self.sess.stop().await;
        self.metrics = None;
        res
    }
}

impl state {
    pub(super) fn new(dirs: dirs, cfg: cfg, boot: bool, guarded: bool) -> Self {
        let mut logs = ring::new(cfg.logs);
        logs.push(src::daemon, lvl::info, "daemon started");
        Self {
            dirs,
            wr: Mutex::new(()),
            logs: Arc::new(Mutex::new(logs)),
            cancel: watch::channel(()).0,
            link: Mutex::new(link::default()),
            status: Mutex::new((
                stat {
                    kill_switch: guarded,
                    ..stat::default()
                },
                None,
            )),
            closed: AtomicBool::new(false),
            want: Mutex::new(boot.then_some(cfg.mode)),
            guarded,
        }
    }

    pub(super) fn close(&self) {
        self.closed.store(true, Ordering::Relaxed);
        self.cancel.send_replace(());
    }

    pub(super) async fn stop(&self) {
        if let Err(err) = self.link.lock().await.stop(self.guarded).await {
            self.log(lvl::warn, &err).await;
        }
    }

    pub(super) async fn handle(&self, req: req) -> Result<resp, String> {
        match req {
            req::hello => Ok(resp::ack),
            req::stat => {
                let (mut st, id) = self.status.lock().await.clone();
                if let Some(id) = id
                    && let Ok(subs) = self.snap()
                {
                    st.server = cur(&subs, &id);
                }
                Ok(resp::stat { st: Box::new(st) })
            }
            req::conn { mode, arg, best } => {
                let cfg = cfg::load(&self.dirs.cfg).map_err(|err| err.to_string())?;
                let mode = mode.unwrap_or(cfg.mode);
                if !matches!(mode.as_str(), "proxy" | "tun") {
                    return Err("invalid connection mode".to_owned());
                }
                let mut want = self.want.lock().await;
                *want = Some(mode.clone());
                let cancel = self.new_conn();
                drop(want);
                self.conn(cancel, &mode, arg.as_deref(), best, false).await
            }
            req::dconn => {
                let mut want = self.want.lock().await;
                *want = None;
                self.new_conn();
                drop(want);
                let mut link = self.link.lock().await;
                let res = link.stop(self.guarded).await;
                #[cfg(target_os = "linux")]
                {
                    link.retry = None;
                }
                self.set_status(stat::default(), None).await;
                res?;
                self.log(lvl::info, "disconnect requested").await;
                Ok(resp::ack)
            }
            req::ls => {
                let _wr = self.wr.lock().await;
                let subs = self.snap()?;
                let cur = self.cur(&subs).await;
                Ok(resp::ls { subs, cur })
            }
            req::probe { args } => self.probe(&args).await,
            req::add { url } => self.up(&url, true).await,
            req::up { url } => self.up(&url, false).await,
            req::rm { url } => self.rm(&url).await,
            req::logs { seq } => {
                let cfg = cfg::load(&self.dirs.cfg).map_err(|err| err.to_string())?;
                let mut logs = self.logs.lock().await;
                logs.cfg(cfg.logs);
                let (lines, seq) = logs.since(seq);
                Ok(resp::logs { lines, seq })
            }
        }
    }

    async fn cur(&self, subs: &[sub_cache::sub]) -> usize {
        let id = self.status.lock().await.1.clone();
        id.as_ref().map_or(0, |id| cur(subs, id))
    }

    async fn set_status(&self, mut st: stat, id: Option<sid>) {
        st.kill_switch = self.guarded;
        *self.status.lock().await = (st, id);
    }

    pub(super) async fn log(&self, lvl: lvl, txt: &str) {
        self.logs.lock().await.push(src::daemon, lvl, txt);
    }
}
