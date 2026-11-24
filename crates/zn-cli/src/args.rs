//! Command-line options: positional arguments, `--name value` / `--name=value` options and `--name`
//! switches, each command declaring the ones it takes. `--` ends the options. Anything undeclared is a
//! usage error (`ZN-C701`) naming what the command accepts.

use std::collections::BTreeMap;

use crate::error::CliError;

/// One option a command accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Opt {
    /// Without the leading `--`.
    pub name: &'static str,
    /// Takes a value (`--host acme.example`); otherwise a switch (`--json`).
    pub value: bool,
}

impl Opt {
    #[must_use]
    pub const fn value(name: &'static str) -> Self {
        Self { name, value: true }
    }

    #[must_use]
    pub const fn switch(name: &'static str) -> Self {
        Self { name, value: false }
    }
}

/// Parsed arguments of one command.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Args {
    pub positional: Vec<String>,
    values: BTreeMap<&'static str, String>,
    switches: Vec<&'static str>,
}

impl Args {
    /// The value of option `name`, when given.
    #[must_use]
    pub fn value(&self, name: &str) -> Option<&str> {
        self.values.get(name).map(String::as_str)
    }

    /// Whether switch `name` was given.
    #[must_use]
    pub fn switch(&self, name: &str) -> bool {
        self.switches.contains(&name)
    }

    /// The value of a required option.
    ///
    /// # Errors
    /// `ZN-C701` when it is missing.
    pub fn required(&self, name: &str, command: &str) -> Result<&str, CliError> {
        self.value(name).ok_or_else(|| {
            CliError::Usage(format!("{command} needs --{name}; see zn {command} --help"))
        })
    }

    /// At most `max` positional arguments.
    ///
    /// # Errors
    /// `ZN-C701` with the extra ones.
    pub fn at_most(&self, max: usize, command: &str) -> Result<(), CliError> {
        match self.positional.get(max..) {
            Some(extra) if !extra.is_empty() => Err(CliError::Usage(format!(
                "zn {command} takes at most {max} argument(s); unexpected: {}",
                extra.join(" ")
            ))),
            _ => Ok(()),
        }
    }
}

/// Whether `args` ask for help (`--help` or `-h` before any `--`).
#[must_use]
pub fn wants_help(args: &[String]) -> bool {
    args.iter()
        .take_while(|a| a.as_str() != "--")
        .any(|a| a == "--help" || a == "-h")
}

/// Parses `args` of `command` against `opts`.
///
/// # Errors
/// `ZN-C701` for an unknown option, a switch given a value, an option without its value, or an
/// option given twice.
pub fn parse(args: &[String], opts: &[Opt], command: &str) -> Result<Args, CliError> {
    let mut out = Args::default();
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        if arg == "--" {
            out.positional.extend(it.by_ref().cloned());
            break;
        }
        let Some(body) = arg.strip_prefix("--") else {
            if arg.len() > 1 && arg.starts_with('-') {
                return Err(unknown(arg, opts, command));
            }
            out.positional.push(arg.clone());
            continue;
        };
        let (name, inline) = match body.split_once('=') {
            Some((n, v)) => (n, Some(v.to_owned())),
            None => (body, None),
        };
        let Some(opt) = opts.iter().find(|o| o.name == name) else {
            return Err(unknown(arg, opts, command));
        };
        let repeated = out.values.contains_key(opt.name) || out.switches.contains(&opt.name);
        if repeated {
            return Err(CliError::Usage(format!(
                "--{} is given twice to zn {command}",
                opt.name
            )));
        }
        if opt.value {
            let value = match inline {
                Some(v) => v,
                None => it
                    .next()
                    .cloned()
                    .ok_or_else(|| CliError::Usage(format!("--{} needs a value", opt.name)))?,
            };
            out.values.insert(opt.name, value);
        } else if inline.is_some() {
            return Err(CliError::Usage(format!(
                "--{} is a switch and takes no value",
                opt.name
            )));
        } else {
            out.switches.push(opt.name);
        }
    }
    Ok(out)
}

fn unknown(arg: &str, opts: &[Opt], command: &str) -> CliError {
    let known: Vec<String> = opts.iter().map(|o| format!("--{}", o.name)).collect();
    let accepts = if known.is_empty() {
        "no options".to_owned()
    } else {
        known.join(", ")
    };
    CliError::Usage(format!(
        "unknown option {arg} for zn {command}, which takes {accepts}"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    const OPTS: &[Opt] = &[Opt::value("host"), Opt::switch("json")];

    fn strings(args: &[&str]) -> Vec<String> {
        args.iter().map(|&a| a.to_owned()).collect()
    }

    #[test]
    fn positionals_values_and_switches() -> Result<(), CliError> {
        let a = parse(
            &strings(&["acme", "--host", "a.example", "--json", "x"]),
            OPTS,
            "t",
        )?;
        assert_eq!(a.positional, ["acme", "x"]);
        assert_eq!(a.value("host"), Some("a.example"));
        assert!(a.switch("json"));
        assert!(!a.switch("host"));
        assert_eq!(a.required("host", "t")?, "a.example");
        let a = parse(&strings(&["--host=b.example", "--", "--json"]), OPTS, "t")?;
        assert_eq!(a.value("host"), Some("b.example"));
        assert_eq!(a.positional, ["--json"]);
        assert!(!a.switch("json"));
        let a = parse(&strings(&["-"]), OPTS, "t")?;
        assert_eq!(a.positional, ["-"]);
        Ok(())
    }

    #[test]
    fn refusals_name_the_problem() {
        let cases: [(&[&str], &str); 6] = [
            (
                &["--port", "1"],
                "unknown option --port for zn t, which takes --host, --json",
            ),
            (&["-x"], "unknown option -x"),
            (&["--host"], "--host needs a value"),
            (&["--json=yes"], "--json is a switch"),
            (&["--json", "--json"], "--json is given twice"),
            (&["--host", "a", "--host=b"], "--host is given twice"),
        ];
        for (args, expected) in cases {
            match parse(&strings(args), OPTS, "t") {
                Err(e) => {
                    assert_eq!(e.code(), "ZN-C701");
                    assert!(e.to_string().contains(expected), "{e}");
                }
                Ok(a) => panic!("{args:?} parsed as {a:?}"),
            }
        }
        match parse(&strings(&["--x"]), &[], "t") {
            Err(e) => assert!(e.to_string().contains("which takes no options"), "{e}"),
            Ok(a) => panic!("parsed {a:?}"),
        }
    }

    #[test]
    fn required_and_at_most() -> Result<(), CliError> {
        let a = parse(&strings(&["a", "b"]), OPTS, "t")?;
        assert!(a.required("host", "t").is_err());
        assert!(a.at_most(2, "t").is_ok());
        let e = a.at_most(1, "t").err().map(|e| e.to_string());
        assert_eq!(
            e.as_deref(),
            Some("ZN-C701: zn t takes at most 1 argument(s); unexpected: b")
        );
        Ok(())
    }

    #[test]
    fn help_is_found_before_the_separator_only() {
        assert!(wants_help(&strings(&["x", "--help"])));
        assert!(wants_help(&strings(&["-h"])));
        assert!(!wants_help(&strings(&["--", "--help"])));
        assert!(!wants_help(&strings(&["x"])));
    }
}
