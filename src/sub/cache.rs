use std::collections::{HashMap, HashSet};
use std::fs::{self, DirBuilder};
use std::io::{self, Write};
use std::path::Path;

use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;
use url::Url;

use crate::cfg::file_err;

const list_file: &str = "subscriptions";
const cache_file: &str = "subs.json";

#[derive(Clone, Deserialize, Serialize)]
pub struct srv {
    pub name: String,
    #[serde(rename = "protocol")]
    pub proto: String,
    pub host: String,
    pub port: u16,
    pub ping_ms: i32,
    pub raw: String,
}

impl srv {
    pub(crate) fn label(&self) -> String {
        let mut proto: String = self
            .proto
            .to_lowercase()
            .chars()
            .filter(|ch| !ch.is_whitespace())
            .collect();
        if self.is_json() && !proto.ends_with("json") {
            proto.push_str(";json");
        }
        proto
    }

    pub(crate) fn is_json(&self) -> bool {
        self.raw.trim_start().starts_with(['{', '['])
    }
}

#[derive(Clone, Default, Deserialize, Serialize)]
pub struct sub {
    pub name: String,
    pub url: String,
    #[serde(rename = "updated_at")]
    pub updated: String,
    #[serde(rename = "auto_update")]
    pub auto_up: i64,
    #[serde(rename = "used_bytes")]
    pub used: i64,
    #[serde(rename = "total_bytes")]
    pub total: i64,
    pub expires: Option<String>,
    pub note: String,
    #[serde(default)]
    pub support_url: String,
    #[serde(default)]
    pub announce_url: String,
    #[serde(rename = "servers")]
    pub srvs: Vec<srv>,
}

pub fn load_urls(dir: &Path) -> Result<Vec<String>, file_err> {
    let path = dir.join(list_file);
    match fs::read(&path) {
        Ok(data) => parse_urls(&path, &data),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(err) => Err(file_err::read(&path, err)),
    }
}

pub fn snap(dir: &Path, cache: &Path) -> Result<Vec<sub>, file_err> {
    let urls = load_urls(dir)?;
    if urls.is_empty() {
        return Ok(Vec::new());
    }
    let mut cached: HashMap<_, _> = load(cache)?
        .into_iter()
        .map(|sub| (sub.url.clone(), sub))
        .collect();
    Ok(urls
        .into_iter()
        .map(|url| {
            cached.remove(&url).unwrap_or_else(|| sub {
                name: Url::parse(&url)
                    .ok()
                    .and_then(|url| url.host_str().map(str::to_owned))
                    .unwrap_or_default(),
                url,
                ..sub::default()
            })
        })
        .collect())
}

pub(crate) fn edit_url(dir: &Path, url: &str, add: bool) -> Result<(), file_err> {
    let path = dir.join(list_file);
    let mut txt = match fs::read_to_string(&path) {
        Ok(txt) => txt,
        Err(err) if err.kind() == io::ErrorKind::NotFound => String::new(),
        Err(err) => return Err(file_err::read(&path, err)),
    };
    let urls = parse_urls(&path, txt.as_bytes())?;
    let has = urls.iter().any(|u| u == url);
    if has == add {
        return Ok(());
    }
    if add {
        if !txt.is_empty() && !txt.ends_with('\n') {
            txt.push('\n');
        }
        txt.push_str(url);
        txt.push('\n');
        parse_urls(&path, txt.as_bytes())?;
    } else {
        txt = txt
            .split_inclusive('\n')
            .filter(|ln| ln.trim_start_matches('\u{feff}').trim() != url)
            .collect();
    }
    write(dir, &path, txt.as_bytes()).map_err(|err| file_err::read(&path, err))
}

fn parse_urls(path: &Path, data: &[u8]) -> Result<Vec<String>, file_err> {
    let data = data.strip_prefix(b"\xef\xbb\xbf").unwrap_or(data);
    let mut seen = HashSet::new();
    let mut urls = Vec::new();
    for (idx, line) in data.split(|byte| *byte == b'\n').enumerate() {
        let line = std::str::from_utf8(line)
            .map_err(|_| file_err::at(path, idx + 1, "expected UTF-8"))?
            .trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let url = Url::parse(line)
            .map_err(|_| file_err::at(path, idx + 1, "invalid subscription URL"))?;
        if !matches!(url.scheme(), "http" | "https")
            || !url.has_host()
            || line.chars().any(char::is_control)
        {
            return Err(file_err::at(path, idx + 1, "invalid subscription URL"));
        }
        if seen.insert(line) {
            urls.push(line.to_owned());
        }
    }
    Ok(urls)
}

pub fn load(dir: &Path) -> Result<Vec<sub>, file_err> {
    let path = dir.join(cache_file);
    let data = match fs::read(&path) {
        Ok(data) => data,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(file_err::read(&path, err)),
    };
    serde_json::from_slice(&data)
        .map_err(|err| file_err::at(&path, err.line().max(1), "invalid subscription cache"))
}

pub fn save(dir: &Path, subs: &[sub]) -> Result<(), file_err> {
    let path = dir.join(cache_file);
    let mut data = serde_json::to_vec(subs)
        .map_err(|_| file_err::read(&path, io::Error::other("cannot encode subscription cache")))?;
    data.push(b'\n');
    write(dir, &path, &data).map_err(|err| file_err::read(&path, err))
}

pub(crate) fn write(dir: &Path, path: &Path, data: &[u8]) -> io::Result<()> {
    let mut builder = DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(dir)?;
    let mut tmp = NamedTempFile::new_in(dir)?;
    tmp.write_all(data)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path)?;
    Ok(())
}
