//! Minimal per-command argument parsing on top of `lexopt`.
//!
//! Each command declares which switches and valued options it accepts;
//! everything else is a positional argument. `--` ends option parsing so
//! text that starts with `-` can be passed.

use std::collections::HashMap;
use std::ffi::OsString;

use anyhow::{Result, bail};
use lexopt::Arg;

/// Parsed arguments of one command.
#[derive(Debug, Default)]
pub struct Args {
    switches: Vec<&'static str>,
    options: HashMap<&'static str, String>,
    pub positional: Vec<OsString>,
}

impl Args {
    /// Parse the remaining arguments. `switches` and `options` list accepted
    /// flags in their spelled form, e.g. `"--force"` or `"-i"`.
    pub fn parse(
        parser: &mut lexopt::Parser,
        switches: &[&'static str],
        options: &[&'static str],
    ) -> Result<Self> {
        let mut args = Args::default();
        while let Some(arg) = parser.next()? {
            let spelled = match &arg {
                Arg::Value(v) => {
                    args.positional.push(v.clone());
                    continue;
                }
                Arg::Long(name) => format!("--{name}"),
                Arg::Short(c) => format!("-{c}"),
            };
            if let Some(name) = switches.iter().find(|s| **s == spelled) {
                args.switches.push(name);
            } else if let Some(name) = options.iter().find(|s| **s == spelled) {
                let value = parser
                    .value()?
                    .into_string()
                    .map_err(|_| anyhow::anyhow!("value of {spelled} is not valid UTF-8"))?;
                args.options.insert(name, value);
            } else {
                return Err(arg.unexpected().into());
            }
        }
        Ok(args)
    }

    pub fn has(&self, switch: &str) -> bool {
        self.switches.contains(&switch)
    }

    pub fn option(&self, name: &str) -> Option<&str> {
        self.options.get(name).map(String::as_str)
    }

    /// Require between `min` and `max` positional arguments.
    pub fn expect(&self, min: usize, max: usize, usage: &str) -> Result<()> {
        let n = self.positional.len();
        if n < min || n > max {
            bail!("usage: saklasak {usage}");
        }
        Ok(())
    }

    /// Positional argument `i` as UTF-8 text.
    pub fn text(&self, i: usize) -> Result<Option<String>> {
        match self.positional.get(i) {
            None => Ok(None),
            Some(v) => match v.clone().into_string() {
                Ok(s) => Ok(Some(s)),
                Err(_) => bail!("argument is not valid UTF-8"),
            },
        }
    }
}
