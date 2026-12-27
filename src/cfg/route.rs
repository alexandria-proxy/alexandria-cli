use std::collections::HashSet;
use std::fs;
use std::io;
use std::net::IpAddr;
use std::path::Path;

use serde::Serialize;

use super::file_err;

#[derive(Default, Serialize)]
pub struct routes {
    pub entries: Vec<String>,
    pub bad: Vec<bad>,
}

#[derive(Serialize)]
pub struct bad {
    #[serde(rename = "line")]
    pub ln: usize,
    pub text: String,
}

pub fn load(dir: &Path) -> Result<routes, file_err> {
    let path = dir.join("route");
    match fs::read(&path) {
        Ok(data) => parse(&path, &data),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(routes::default()),
        Err(err) => Err(file_err::read(&path, err)),
    }
}

fn parse(path: &Path, data: &[u8]) -> Result<routes, file_err> {
    let data = data.strip_prefix(b"\xef\xbb\xbf").unwrap_or(data);
    let mut routes = routes::default();
    let mut seen = HashSet::new();
    for (idx, ln) in data.split(|byte| *byte == b'\n').enumerate() {
        let ln =
            std::str::from_utf8(ln).map_err(|_| file_err::at(path, idx + 1, "expected UTF-8"))?;
        let val = ln.split_once('#').map_or(ln, |(val, _)| val).trim();
        if val.is_empty() {
            continue;
        }
        if !valid(val) {
            routes.bad.push(bad {
                ln: idx + 1,
                text: val.to_owned(),
            });
        } else if seen.insert(val.to_lowercase()) {
            routes.entries.push(val.to_owned());
        }
    }
    Ok(routes)
}

pub fn valid(val: &str) -> bool {
    if val.parse::<IpAddr>().is_ok() {
        return true;
    }
    if let Some((addr, pfx)) = val.split_once('/') {
        let (Ok(addr), Ok(pfx)) = (addr.parse::<IpAddr>(), pfx.parse::<u8>()) else {
            return false;
        };
        return pfx <= if addr.is_ipv4() { 32 } else { 128 };
    }
    val.contains('.') && !val.contains([' ', '\t', '\\', '#']) && !val.chars().any(char::is_control)
}
