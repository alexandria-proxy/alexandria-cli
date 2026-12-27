use std::fmt::Write as _;

use super::{cmd, opt, opts, optval};

impl opt {
    pub(super) fn label(self) -> String {
        let mut label = match self.short {
            Some(short) => format!("-{short}, -{}", self.name),
            None => format!("-{}", self.name),
        };
        match self.val {
            optval::boolval => {}
            optval::text(arg) => write!(label, " {arg}").unwrap(),
            optval::optarg(arg) => write!(label, "[={arg}]").unwrap(),
        }
        label
    }
}

impl cmd {
    pub(super) fn help(&self, path: &[&str]) -> String {
        let name = path.join(" ");
        let mut out = format!("Usage: {name} [OPTION]...");
        if !self.usage.is_empty() {
            write!(out, " {}", self.usage).unwrap();
        }
        writeln!(out, "\n{}.", self.desc).unwrap();
        if !self.aliases.is_empty() {
            writeln!(out, "\nAliases: {}", self.aliases.join(", ")).unwrap();
        }
        if !self.kids.is_empty() {
            out.push_str("\nCommands:\n");
            let width = self
                .kids
                .iter()
                .map(|cmd| cmd.name.len())
                .max()
                .unwrap_or(0);
            for cmd in self.kids {
                writeln!(out, "  {:width$}  {}", cmd.name, cmd.desc).unwrap();
            }
        }
        out.push_str("\nOptions:\n");
        let shown: Vec<_> = opts(self, path)
            .filter(|opt| !opt.desc.is_empty())
            .map(|opt| (opt.label(), opt.desc))
            .collect();
        let width = shown
            .iter()
            .map(|(label, _)| label.len())
            .max()
            .unwrap_or(0);
        for (label, desc) in shown {
            writeln!(out, "  {label:width$}  {desc}").unwrap();
        }
        out
    }
}
