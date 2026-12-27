pub mod ctl;
mod help;
mod tree;

use std::collections::HashMap;
use std::fmt;

use crate::cfg::sort;

use self::tree::root_cmd;

pub const program: &str = "alexandria-cli";

#[derive(Clone, Copy, PartialEq, Eq)]
enum optval {
    boolval,
    text(&'static str),
    optarg(&'static str),
}

#[derive(Clone, Copy)]
struct opt {
    name: &'static str,
    short: Option<char>,
    val: optval,
    desc: &'static str,
}

impl opt {
    const fn new(name: &'static str, short: Option<char>, val: optval, desc: &'static str) -> Self {
        Self {
            name,
            short,
            val,
            desc,
        }
    }
}

const help_opt: opt = opt::new(
    "help",
    Some('h'),
    optval::boolval,
    "Display this help and exit",
);
const ver_opt: opt = opt::new(
    "version",
    None,
    optval::boolval,
    "Display version information",
);
const json_opt: opt = opt::new("json", Some('j'), optval::boolval, "Print JSON");
const verb_opt: opt = opt::new(
    "verbose",
    Some('v'),
    optval::boolval,
    "Explain what is being done",
);
const force_opt: opt = opt::new("force", Some('f'), optval::boolval, "Skip confirmation");
const global_opts: &[opt] = &[
    help_opt,
    opt::new("dir", None, optval::text("DIR"), ""),
    opt::new("color", None, optval::optarg("WHEN"), ""),
];

struct cmd {
    name: &'static str,
    aliases: &'static [&'static str],
    usage: &'static str,
    desc: &'static str,
    opts: &'static [opt],
    min: usize,
    max: usize,
    kids: &'static [cmd],
}

impl cmd {
    const fn leaf(
        name: &'static str,
        aliases: &'static [&'static str],
        usage: &'static str,
        desc: &'static str,
        opts: &'static [opt],
        min: usize,
        max: usize,
    ) -> Self {
        Self {
            name,
            aliases,
            usage,
            desc,
            opts,
            min,
            max,
            kids: &[],
        }
    }

    const fn parent(
        name: &'static str,
        aliases: &'static [&'static str],
        desc: &'static str,
        opts: &'static [opt],
        kids: &'static [Self],
    ) -> Self {
        Self {
            kids,
            ..Self::leaf(name, aliases, "COMMAND", desc, opts, 0, 0)
        }
    }

    fn kid(&self, name: &str) -> Option<&Self> {
        self.kids
            .iter()
            .find(|cmd| name == cmd.name || cmd.aliases.contains(&name))
    }
}

fn opts(cmd: &cmd, path: &[&str]) -> impl Iterator<Item = opt> {
    let parent_opts: &[opt] = if path.len() > 2 && path[1] == "reset" {
        &[force_opt, verb_opt]
    } else {
        &[]
    };
    cmd.opts
        .iter()
        .chain(parent_opts)
        .chain(global_opts)
        .copied()
}

#[derive(Debug)]
pub struct inv {
    path: Vec<&'static str>,
    pub args: Vec<String>,
    opts: HashMap<&'static str, String>,
}

impl inv {
    pub fn cmd(&self) -> &[&'static str] {
        &self.path[1..]
    }

    pub fn val(&self, name: &str) -> Option<&str> {
        self.opts.get(name).map(String::as_str)
    }

    pub fn on(&self, name: &str) -> bool {
        self.val(name) == Some("true")
    }
}

#[derive(Debug)]
pub enum act {
    help(String),
    ver,
    run(inv),
}

#[derive(Debug)]
pub struct arg_err {
    cmd: String,
    msg: String,
}

impl arg_err {
    pub fn new(path: &[&str], msg: impl Into<String>) -> Self {
        Self {
            cmd: path.join(" "),
            msg: msg.into(),
        }
    }
}

impl fmt::Display for arg_err {
    fn fmt(&self, fmt: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(fmt, "{}. Try '{} -help'.", self.msg, self.cmd)
    }
}

pub fn parse(argv: &[String]) -> Result<act, arg_err> {
    let mut cmd = &root_cmd;
    let mut inv = inv {
        path: vec![program],
        args: Vec::new(),
        opts: HashMap::new(),
    };
    let mut argv = argv.iter();
    let mut parse_opts = true;

    while let Some(arg) = argv.next() {
        if parse_opts && arg == "--" {
            parse_opts = false;
        } else if parse_opts && arg.starts_with('-') && arg != "-" {
            let avail = || opts(cmd, &inv.path);
            read_opt(arg, &mut argv, avail, &mut inv.opts)
                .map_err(|msg| arg_err::new(&inv.path, msg))?;
        } else if !cmd.kids.is_empty() && parse_opts {
            cmd = cmd
                .kid(arg)
                .ok_or_else(|| arg_err::new(&inv.path, "unknown command"))?;
            inv.path.push(cmd.name);
        } else {
            inv.args.push(arg.clone());
        }
    }

    if inv.on("help") {
        return Ok(act::help(cmd.help(&inv.path)));
    }
    if inv.cmd() == ["help"] {
        let mut target = &root_cmd;
        let mut path = vec![program];
        for arg in &inv.args {
            target = target
                .kid(arg)
                .ok_or_else(|| arg_err::new(&inv.path, "unknown help topic"))?;
            path.push(target.name);
        }
        return Ok(act::help(target.help(&path)));
    }
    let err = |msg| arg_err::new(&inv.path, msg);
    if inv.args.len() < cmd.min {
        return Err(err("missing operand"));
    }
    if inv.args.len() > cmd.max {
        return Err(err("extra operand"));
    }
    if inv.opts.contains_key("version") && !inv.cmd().is_empty() {
        return Err(err("-version is a root option"));
    }
    if inv.on("firewall") {
        if !inv.cmd().is_empty()
            || inv.val("dir").is_some()
            || ["daemon", "autoconnect", "service", "version", "init-config"]
                .iter()
                .any(|opt| inv.on(opt))
        {
            return Err(err(
                "-firewall must be used without a command or runtime options",
            ));
        }
        return Ok(act::run(inv));
    }
    if inv.on("init-config") {
        if !inv.cmd().is_empty()
            || ["daemon", "autoconnect", "service", "version"]
                .iter()
                .any(|opt| inv.on(opt))
        {
            return Err(err(
                "-init-config must be used without a command or runtime options",
            ));
        }
        check(&inv)?;
        return Ok(act::run(inv));
    }
    if ["daemon", "autoconnect", "service"]
        .iter()
        .any(|opt| inv.opts.contains_key(opt))
        && !inv.cmd().is_empty()
    {
        return Err(err("daemon options must be used without a command"));
    }
    if inv.on("version") {
        return Ok(act::ver);
    }
    if !cmd.kids.is_empty() && !inv.on("daemon") {
        return Ok(act::help(cmd.help(&inv.path)));
    }

    check(&inv)?;
    Ok(act::run(inv))
}

fn read_opt<'a, I: Iterator<Item = opt>>(
    arg: &'a str,
    argv: &mut impl Iterator<Item = &'a String>,
    avail: impl Fn() -> I,
    opts: &mut HashMap<&'static str, String>,
) -> Result<(), String> {
    let long = arg.starts_with("--");
    let optstr = if long { &arg[2..] } else { &arg[1..] };
    let (name, val) = match optstr.split_once('=') {
        Some((name, val)) => (name, Some(val)),
        None => (optstr, None),
    };
    let exact = avail().find(|f| f.name == name);
    if let Some(opt) = exact {
        return set_opt(opt, val, argv, opts);
    }
    if long {
        return Err("unrecognized option".to_owned());
    }

    for (off, short) in optstr.char_indices() {
        let opt = avail()
            .find(|f| f.short == Some(short))
            .ok_or_else(|| "unrecognized option".to_owned())?;
        let rest = &optstr[off + short.len_utf8()..];
        if let Some(val) = rest.strip_prefix('=') {
            return set_opt(opt, Some(val), argv, opts);
        }
        if opt.val != optval::boolval {
            return set_opt(opt, (!rest.is_empty()).then_some(rest), argv, opts);
        }
        set_opt(opt, None, argv, opts)?;
    }
    Ok(())
}

fn set_opt<'a>(
    opt: opt,
    argval: Option<&'a str>,
    argv: &mut impl Iterator<Item = &'a String>,
    opts: &mut HashMap<&'static str, String>,
) -> Result<(), String> {
    let val = match opt.val {
        optval::boolval => match argval {
            None | Some("1" | "t" | "T" | "true" | "TRUE" | "True") => "true",
            Some("0" | "f" | "F" | "false" | "FALSE" | "False") => "false",
            Some(_) => return Err(format!("invalid boolean for '-{}'", opt.name)),
        },
        optval::optarg(_) => argval.unwrap_or("always"),
        optval::text(_) => argval
            .or_else(|| argv.next().map(String::as_str).filter(|val| *val != "--"))
            .ok_or_else(|| format!("option '-{}' requires an argument", opt.name))?,
    };
    opts.insert(opt.name, val.to_owned());
    Ok(())
}

fn check(inv: &inv) -> Result<(), arg_err> {
    let err = |msg| arg_err::new(&inv.path, msg);
    if let Some(color) = inv.val("color")
        && !matches!(
            color,
            "always" | "yes" | "force" | "never" | "no" | "none" | "auto" | "tty" | "if-tty"
        )
    {
        return Err(err(
            "invalid '-color' value (expected always, never or auto)",
        ));
    }
    match inv.cmd() {
        ["conn"] if inv.on("tun") && inv.on("proxy") => {
            Err(err("-tun and -proxy are mutually exclusive"))
        }
        ["stat"] if inv.on("watch") && (inv.on("json") || inv.on("quiet")) => {
            Err(err("-watch is incompatible with -json and -quiet"))
        }
        ["ls"]
            if inv
                .val("sort")
                .is_some_and(|val| val != "none" && sort::parse(val).is_none()) =>
        {
            Err(err(
                "invalid '-sort' value (expected default, ping or name)",
            ))
        }
        ["logs"]
            if inv
                .val("lines")
                .is_some_and(|val| val.parse::<usize>().is_err()) =>
        {
            Err(err(
                "invalid '-lines' value (expected a non-negative integer)",
            ))
        }
        ["completion"] if !matches!(inv.args[0].as_str(), "bash" | "zsh" | "fish") => {
            Err(err("unsupported shell (expected bash, zsh or fish)"))
        }
        _ => Ok(()),
    }
}
