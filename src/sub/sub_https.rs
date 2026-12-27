use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use hickory_proto::op::{Message, MessageType, OpCode, Query, ResponseCode};
use hickory_proto::rr::{Name, RData, RecordType};
use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, HeaderMap, LOCATION};
use reqwest::{Client, ClientBuilder, Response, StatusCode};
use url::Url;

use crate::cfg::cfg;

const dns_mime: &str = "application/dns-message";
const redir_max: usize = 10;
const sub_max: usize = 4 << 20;
const dns_max: usize = u16::MAX as usize;

pub struct sub_resp {
    pub hdrs: HeaderMap,
    pub body: Vec<u8>,
}

pub async fn fetch(cfg: &cfg, url: &str, hdrs: &HeaderMap) -> Result<sub_resp, String> {
    let url = Url::parse(url.trim()).map_err(|_| "invalid subscription URL")?;
    chk_https(&url)?;
    let tmo = Duration::from_secs(cfg.subs.tmo_s.into());
    tokio::time::timeout(tmo, get(cfg, url, hdrs.clone(), tmo / 2))
        .await
        .map_err(|_| "subscription request timed out".to_owned())?
}

async fn get(
    cfg: &cfg,
    mut url: Url,
    mut hdrs: HeaderMap,
    doh_tmo: Duration,
) -> Result<sub_resp, String> {
    for nredir in 0..=redir_max {
        let mut builder = http_client();
        if let Some(host) = url.domain() {
            match lookup(cfg, host, doh_tmo).await {
                Ok(addrs) => builder = resolve(builder, host, addrs),
                Err(err) if cfg.doh_force => return Err(format!("DoH: {err}")),
                Err(_) => {}
            }
        }

        let client = builder.build().map_err(http_err)?;
        let req = client
            .get(url)
            .headers(hdrs.clone())
            .build()
            .map_err(http_err)?;
        if let Some(val) = req.headers().get(AUTHORIZATION) {
            hdrs.insert(AUTHORIZATION, val.clone());
        }
        let resp = client.execute(req).await.map_err(http_err)?;

        match resp.status() {
            StatusCode::OK => {
                let hdrs = resp.headers().clone();
                let body = read_body(resp, sub_max).await?;
                return Ok(sub_resp { hdrs, body });
            }
            StatusCode::MOVED_PERMANENTLY
            | StatusCode::FOUND
            | StatusCode::SEE_OTHER
            | StatusCode::TEMPORARY_REDIRECT
            | StatusCode::PERMANENT_REDIRECT => {
                if nredir == redir_max {
                    return Err("subscription redirect limit exceeded".to_owned());
                }
                url = redir_url(&resp, &mut hdrs)?;
            }
            status => return Err(format!("subscription server returned HTTP {status}")),
        }
    }
    unreachable!("redirect count is bounded")
}

fn redir_url(resp: &Response, hdrs: &mut HeaderMap) -> Result<Url, &'static str> {
    let loc = resp
        .headers()
        .get(LOCATION)
        .and_then(|val| val.to_str().ok())
        .ok_or("subscription redirect is missing a valid Location header")?;
    let prev = resp.url();
    let next = prev
        .join(loc)
        .map_err(|_| "invalid subscription redirect URL")?;
    chk_https(&next)?;
    if !next.username().is_empty() || next.password().is_some() {
        return Err("credentials in subscription redirect URL");
    }
    if next.origin() != prev.origin() {
        hdrs.clear();
    }
    Ok(next)
}

fn chk_https(url: &Url) -> Result<(), &'static str> {
    if url.scheme() != "https" || !url.has_host() {
        return Err("subscription URL must use HTTPS");
    }
    Ok(())
}

fn http_client() -> ClientBuilder {
    Client::builder()
        .https_only(true)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .referer(false)
}

fn resolve(
    builder: ClientBuilder,
    host: &str,
    addrs: impl IntoIterator<Item = IpAddr>,
) -> ClientBuilder {
    let addrs: Vec<_> = addrs.into_iter().map(|ip| SocketAddr::new(ip, 0)).collect();
    builder.resolve_to_addrs(host, &addrs)
}

pub(crate) async fn lookup(cfg: &cfg, host: &str, tmo: Duration) -> Result<Vec<IpAddr>, String> {
    lookup_with(http_client(), cfg, host, tmo, &cfg.doh_ips).await
}

#[cfg(target_os = "linux")]
pub(crate) async fn lookup_via(
    cfg: &cfg,
    host: &str,
    tmo: Duration,
    dev: &str,
    addr: IpAddr,
) -> Result<Vec<IpAddr>, String> {
    lookup_with(http_client().interface(dev), cfg, host, tmo, &[addr]).await
}

async fn lookup_with(
    builder: ClientBuilder,
    cfg: &cfg,
    host: &str,
    tmo: Duration,
    addrs: &[IpAddr],
) -> Result<Vec<IpAddr>, String> {
    let mut builder = builder.timeout(tmo);
    if let Some(doh_host) = cfg.doh_url.domain() {
        if addrs.is_empty() {
            if cfg.doh_force {
                return Err("missing bootstrap addresses".to_owned());
            }
        } else {
            builder = resolve(builder, doh_host, addrs.iter().copied());
        }
    }
    let client = builder.build().map_err(http_err)?;
    let mut name = Name::from_ascii(host).map_err(|_| "invalid DNS name")?;
    name.set_fqdn(true);
    let (ipv4, ipv6) = tokio::join!(
        query(&client, &cfg.doh_url, &name, RecordType::A),
        query(&client, &cfg.doh_url, &name, RecordType::AAAA),
    );
    let (mut addrs, v4_err) = match ipv4 {
        Ok(addrs) => (addrs, None),
        Err(err) => (Vec::new(), Some(err)),
    };
    match ipv6 {
        Ok(ipv6) => addrs.extend(ipv6),
        Err(err) if addrs.is_empty() => return Err(v4_err.unwrap_or(err)),
        Err(_) => {}
    }
    if addrs.is_empty() {
        return Err(v4_err.unwrap_or_else(|| "no IP addresses in DNS response".to_owned()));
    }
    Ok(addrs)
}

async fn query(
    client: &Client,
    ep: &Url,
    name: &Name,
    record_type: RecordType,
) -> Result<Vec<IpAddr>, String> {
    let q = Query::query(name.clone(), record_type);
    let mut msg = Message::new(0, MessageType::Query, OpCode::Query);
    msg.metadata.recursion_desired = true;
    msg.queries.push(q.clone());
    let body = msg.to_vec().map_err(|_| "cannot encode DNS query")?;

    let resp = client
        .post(ep.clone())
        .header(ACCEPT, dns_mime)
        .header(CONTENT_TYPE, dns_mime)
        .body(body)
        .send()
        .await
        .map_err(http_err)?;
    if resp.status() != StatusCode::OK {
        return Err(format!("resolver returned HTTP {}", resp.status()));
    }
    let mime = resp
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|val| val.to_str().ok())
        .and_then(|val| val.split(';').next());
    if !mime.is_some_and(|val| val.trim().eq_ignore_ascii_case(dns_mime)) {
        return Err("invalid DNS response content type".to_owned());
    }
    let body = read_body(resp, dns_max).await?;
    let ans = Message::from_vec(&body).map_err(|_| "cannot decode DNS response")?;
    addrs(&ans, &q)
}

fn addrs(ans: &Message, q: &Query) -> Result<Vec<IpAddr>, String> {
    let hdr = ans.metadata;
    if hdr.id != 0
        || hdr.message_type != MessageType::Response
        || hdr.op_code != OpCode::Query
        || hdr.truncation
        || ans.queries.as_slice() != std::slice::from_ref(q)
    {
        return Err("DNS response does not match the query".to_owned());
    }
    if hdr.response_code != ResponseCode::NoError {
        return Err(format!("resolver returned DNS {}", hdr.response_code));
    }

    let mut name = q.name();
    for _ in 0..=ans.answers.len() {
        let mut addrs = Vec::new();
        let mut alias = None;
        for rr in ans
            .answers
            .iter()
            .filter(|rr| &rr.name == name && rr.dns_class == q.query_class())
        {
            match (&rr.data, q.query_type()) {
                (RData::A(ip), RecordType::A) => addrs.push(IpAddr::V4(ip.0)),
                (RData::AAAA(ip), RecordType::AAAA) => addrs.push(IpAddr::V6(ip.0)),
                (RData::CNAME(target), _) => alias = Some(&target.0),
                _ => {}
            }
        }
        if addrs.is_empty()
            && let Some(alias) = alias
        {
            name = alias;
            continue;
        }
        return Ok(addrs);
    }
    Err("cyclic alias in DNS response".to_owned())
}

async fn read_body(mut resp: Response, limit: usize) -> Result<Vec<u8>, &'static str> {
    if resp
        .content_length()
        .is_some_and(|length| length > limit as u64)
    {
        return Err("response exceeds the size limit");
    }
    let mut body = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(http_err)? {
        if chunk.len() > limit - body.len() {
            return Err("response exceeds the size limit");
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

fn http_err(err: reqwest::Error) -> &'static str {
    if err.is_timeout() {
        "HTTPS request timed out"
    } else if err.is_connect() {
        "cannot establish an HTTPS connection"
    } else if err.is_builder() {
        "cannot prepare an HTTPS request"
    } else {
        "HTTPS transport failed"
    }
}
