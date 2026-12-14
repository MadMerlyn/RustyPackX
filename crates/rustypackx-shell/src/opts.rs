//! A small Mono.Options compatible parser: `-i=x`, `-i:x`, `-i x`, `--input=x`, `/i x`, `-s`, `-s+`, `-s-`.
//! Unknown options are ignored, so the global `-a=action` can share the argument list.

use std::collections::HashMap;

pub struct Opt {
    /// e.g. `["i", "input"]`; the first name is the key.
    pub names: &'static [&'static str],
    pub takes_value: bool,
    pub description: &'static str,
}

pub const fn flag(names: &'static [&'static str], description: &'static str) -> Opt {
    Opt { names, takes_value: false, description }
}

pub const fn value(names: &'static [&'static str], description: &'static str) -> Opt {
    Opt { names, takes_value: true, description }
}

#[derive(Default, Debug)]
pub struct Parsed {
    values: HashMap<&'static str, String>,
    flags: HashMap<&'static str, bool>,
}

impl Parsed {
    pub fn get(&self, key: &str) -> String {
        self.values.get(key).cloned().unwrap_or_default()
    }

    pub fn flag(&self, key: &str) -> bool {
        self.flags.get(key).copied().unwrap_or(false)
    }
}

/// An error shown to the user with the action's help.
#[derive(Debug)]
pub struct OptionError(pub String);

impl<S: Into<String>> From<S> for OptionError {
    fn from(s: S) -> Self {
        Self(s.into())
    }
}

fn split_option(arg: &str) -> Option<(&str, Option<&str>)> {
    let rest = arg.strip_prefix("--").or_else(|| arg.strip_prefix('-')).or_else(|| arg.strip_prefix('/'))?;
    if rest.is_empty() {
        return None;
    }
    Some(match rest.find([':', '=']) {
        Some(i) => (&rest[..i], Some(&rest[i + 1..])),
        None => (rest, None),
    })
}

pub fn parse(args: &[String], spec: &[Opt]) -> Result<Parsed, OptionError> {
    let mut parsed = Parsed::default();
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        i += 1;
        let Some((name, inline)) = split_option(arg) else { continue };
        let (bare, toggle) = match name.strip_suffix('+') {
            Some(b) => (b, Some(true)),
            None => match name.strip_suffix('-') {
                Some(b) => (b, Some(false)),
                None => (name, None),
            },
        };
        let Some(opt) = spec.iter().find(|o| o.names.contains(&bare)) else { continue };
        let key = opt.names[0];
        if opt.takes_value {
            let value = match inline {
                Some(v) => v.to_string(),
                None if i < args.len() => {
                    i += 1;
                    args[i - 1].clone()
                }
                None => return Err(format!("Missing required value for option '{arg}'.").into()),
            };
            parsed.values.insert(key, value);
        } else {
            parsed.flags.insert(key, toggle.unwrap_or(true));
        }
    }
    Ok(parsed)
}

/// Option descriptions in Mono.Options' layout.
pub fn describe(spec: &[Opt]) -> String {
    let mut out = String::new();
    for opt in spec {
        let mut names: Vec<String> =
            opt.names.iter().map(|n| if n.len() == 1 { format!("-{n}") } else { format!("--{n}") }).collect();
        if opt.takes_value
            && let Some(last) = names.last_mut()
        {
            last.push_str("=VALUE");
        }
        let left = format!("  {}", names.join(", "));
        if left.len() < 29 {
            out.push_str(&format!("{left:<29}{}\n", opt.description));
        } else {
            out.push_str(&format!("{left}\n{:29}{}\n", "", opt.description));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const SPEC: [Opt; 3] =
        [value(&["i", "input"], "Input"), flag(&["s", "scrub"], "Scrub"), flag(&["w", "wait"], "Wait")];

    fn args(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn parses_mono_forms() {
        let p = parse(&args(&["-a=convert", "-i", "C:\\x y.iso", "-s", "-w-"]), &SPEC).unwrap();
        assert_eq!(p.get("i"), "C:\\x y.iso");
        assert!(p.flag("s"));
        assert!(!p.flag("w"));
        let p = parse(&args(&["--input=a.iso"]), &SPEC).unwrap();
        assert_eq!(p.get("i"), "a.iso");
        let p = parse(&args(&["-i:C:\\a.iso"]), &SPEC).unwrap();
        assert_eq!(p.get("i"), "C:\\a.iso");
        assert!(parse(&args(&["-i"]), &SPEC).is_err());
    }
}
