use std::time::{Duration, Instant};

use serde_json::Value;

use super::bind;
use crate::ipc::stat;

pub(crate) struct meter {
    http: reqwest::Client,
    url: String,
    in_cnt: bool,
    at: Option<Instant>,
    raw: [u64; 2],
    total: [u64; 2],
    rate: [u64; 2],
    miss: u32,
}

impl meter {
    pub fn new(port: u16, in_cnt: bool) -> Option<Self> {
        let http = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_millis(900))
            .build()
            .ok()?;
        Some(Self {
            http,
            url: format!("http://{bind}:{port}/debug/vars"),
            in_cnt,
            at: None,
            raw: [0; 2],
            total: [0; 2],
            rate: [0; 2],
            miss: 0,
        })
    }

    pub async fn poll(&mut self) {
        if let Some(raw) = self.read().await {
            let now = Instant::now();
            let dt = self.at.replace(now).map(|at| (now - at).as_secs_f64());
            for (i, cnt) in raw.into_iter().enumerate() {
                let delta = cnt.checked_sub(self.raw[i]).unwrap_or(cnt);
                self.total[i] = self.total[i].saturating_add(delta);
                self.rate[i] = dt.map_or(0, |dt| (delta as f64 / dt) as u64);
            }
            self.raw = raw;
            self.miss = 0;
        } else {
            self.miss = self.miss.saturating_add(1);
            if self.miss >= 3 {
                self.rate = [0; 2];
            }
        }
    }

    pub fn apply(&self, st: &mut stat) {
        [st.up_rate, st.down_rate] = self.rate;
        [st.up_total, st.down_total] = self.total;
    }

    async fn read(&self) -> Option<[u64; 2]> {
        let mut resp = self
            .http
            .get(&self.url)
            .send()
            .await
            .ok()?
            .error_for_status()
            .ok()?;
        let mut data = Vec::new();
        while let Some(chunk) = resp.chunk().await.ok()? {
            if data.len() + chunk.len() > 1 << 20 {
                return None;
            }
            data.extend_from_slice(&chunk);
        }
        let val: Value = serde_json::from_slice(&data).ok()?;
        let stats = &val["stats"];
        if self.in_cnt
            && let Some(ins) = stats["inbound"].as_object()
            && (ins.contains_key("socks") || ins.contains_key("http"))
        {
            let [su, sd] = counters(&stats["inbound"]["socks"]);
            let [hu, hd] = counters(&stats["inbound"]["http"]);
            return Some([su.saturating_add(hu), sd.saturating_add(hd)]);
        }
        let obs = stats["outbound"].as_object()?;
        if let Some(ctr) = obs.get("proxy") {
            return Some(counters(ctr));
        }
        let mut cnt = [0u64; 2];
        for (tag, ctr) in obs {
            if !matches!(
                tag.as_str(),
                "direct" | "block" | "metrics_out" | "api" | "dns-out"
            ) {
                let [up, down] = counters(ctr);
                cnt = [cnt[0].saturating_add(up), cnt[1].saturating_add(down)];
            }
        }
        Some(cnt)
    }
}

fn counters(val: &Value) -> [u64; 2] {
    [
        val["uplink"].as_u64().unwrap_or(0),
        val["downlink"].as_u64().unwrap_or(0),
    ]
}
