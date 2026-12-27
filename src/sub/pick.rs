use std::collections::HashSet;
use std::fmt;

use super::cache::{srv, sub};
use crate::cfg::sort;

#[derive(Clone, Copy)]
pub struct row<'a> {
    pub num: usize,
    pub si: usize,
    pub idx: usize,
    pub srv: &'a srv,
}

#[derive(Debug, PartialEq, Eq)]
pub enum pick_err {
    empty,
    miss,
    num(i64),
    ambig(Vec<usize>),
}

impl fmt::Display for pick_err {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::empty => out.write_str("list is empty"),
            Self::miss => out.write_str("no match"),
            Self::num(num) => write!(out, "number {{{num}}} is out of range"),
            Self::ambig(nums) => {
                out.write_str("ambiguous match; use one of")?;
                for num in nums {
                    write!(out, " {{{num}}}")?;
                }
                Ok(())
            }
        }
    }
}

impl std::error::Error for pick_err {}

pub(crate) fn all(subs: &[sub]) -> impl Iterator<Item = row<'_>> {
    subs.iter()
        .enumerate()
        .flat_map(|(si, sub)| {
            sub.srvs
                .iter()
                .enumerate()
                .map(move |(idx, srv)| (si, idx, srv))
        })
        .enumerate()
        .map(|(pos, (si, idx, srv))| row {
            num: pos + 1,
            si,
            idx,
            srv,
        })
}

pub fn rows(subs: &[sub], order: sort, rev: bool, uniq: bool) -> Vec<Vec<row<'_>>> {
    let mut groups = vec![Vec::new(); subs.len()];
    let mut seen = HashSet::new();
    for row in all(subs) {
        let srv = row.srv;
        if uniq
            && !srv.host.is_empty()
            && !seen.insert((srv.proto.to_lowercase(), &srv.host, srv.port))
        {
            continue;
        }
        groups[row.si].push(row);
    }
    for group in &mut groups {
        match order {
            sort::default => {}
            sort::ping => group.sort_by_key(|row| rank(row.srv.ping_ms)),
            sort::name => group.sort_by_cached_key(|row| row.srv.name.to_lowercase()),
        }
        if rev {
            group.reverse();
        }
    }
    groups
}

pub fn tries(subs: &[sub], order: sort) -> Vec<row<'_>> {
    if order != sort::ping {
        return rows(subs, order, false, false)
            .into_iter()
            .flatten()
            .collect();
    }
    let mut rows: Vec<_> = all(subs).filter(|row| row.srv.ping_ms > 0).collect();
    rows.sort_by_key(|row| row.srv.ping_ms);
    rows
}

fn rank(ms: i32) -> i32 {
    if ms > 0 { ms } else { i32::MAX }
}

fn num(arg: &str) -> Option<i64> {
    arg.trim_matches(['{', '}']).parse().ok()
}

fn idx(num: i64) -> Result<usize, pick_err> {
    num.checked_sub(1)
        .and_then(|idx| usize::try_from(idx).ok())
        .ok_or(pick_err::num(num))
}

pub fn find_srv<'a>(subs: &'a [sub], arg: &str) -> Result<row<'a>, pick_err> {
    if subs.iter().all(|sub| sub.srvs.is_empty()) {
        return Err(pick_err::empty);
    }
    if let Some(num) = num(arg) {
        return all(subs).nth(idx(num)?).ok_or(pick_err::num(num));
    }
    let arg = arg.to_lowercase();
    let mut exact = Vec::new();
    let mut hits = Vec::new();
    for row in all(subs) {
        let name = row.srv.name.to_lowercase();
        let bare = name
            .trim_start_matches(|ch| ('\u{1f1e6}'..='\u{1f1ff}').contains(&ch))
            .trim();
        if name == arg || bare == arg {
            exact.push(row);
        }
        if name.contains(&arg) {
            hits.push(row);
        }
    }
    if let [row] = exact.as_slice() {
        return Ok(*row);
    }
    match hits.as_slice() {
        [] => Err(pick_err::miss),
        [row] => Ok(*row),
        rows => Err(pick_err::ambig(rows.iter().map(|row| row.num).collect())),
    }
}

pub fn find_sub(subs: &[sub], arg: &str) -> Result<usize, pick_err> {
    if subs.is_empty() {
        return Err(pick_err::empty);
    }
    if let Some(num) = num(arg) {
        let idx = idx(num)?;
        return (idx < subs.len()).then_some(idx).ok_or(pick_err::num(num));
    }
    let key = arg.to_lowercase();
    let mut hits = Vec::new();
    for (idx, sub) in subs.iter().enumerate() {
        let name = sub.name.to_lowercase();
        if sub.url == arg || name == key {
            return Ok(idx);
        }
        if name.contains(&key) {
            hits.push(idx);
        }
    }
    match hits.as_slice() {
        [] => Err(pick_err::miss),
        [idx] => Ok(*idx),
        hits => Err(pick_err::ambig(hits.iter().map(|i| i + 1).collect())),
    }
}
