//! From a command line to a `Request`. What each command takes is in one place, the table in `command.rs`.
use crate::{refuse, Request, TABLE};
use std::collections::VecDeque;

/// One command of the table.
pub(crate) struct Entry {
    pub words: &'static [&'static str],
    pub shape: fn(&mut Shape),
    pub read: fn(&mut Given) -> Result<Request, String>,
}

/// What a command takes, as its fields say.
#[derive(Default)]
pub(crate) struct Shape {
    /// Flags with a value.
    vals: Vec<&'static str>,
    /// Flags without one.
    flags: Vec<&'static str>,
    /// Flags with a value that may be repeated.
    repeated: Vec<&'static str>,
    /// Arguments after the command words, at most.
    places: usize,
}

/// What a command line gave.
#[derive(Default)]
pub(crate) struct Given {
    places: VecDeque<String>,
    vals: Vec<(String, String)>,
    flags: Vec<String>,
}

/// A field of a command: which flags or places it stands for, and how it is read. Without a flag it is the next argument.
pub(crate) trait Field: Sized {
    fn shape(names: &'static [&'static str], s: &mut Shape);
    fn read(names: &'static [&'static str], g: &mut Given) -> Result<Self, String>;
}

impl Field for Option<String> {
    fn shape(names: &'static [&'static str], s: &mut Shape) {
        s.vals.extend(names);
        s.places += usize::from(names.is_empty());
    }
    fn read(names: &'static [&'static str], g: &mut Given) -> Result<Self, String> {
        Ok(match names.first() {
            Some(n) => g.vals.iter().find(|(k, _)| k == n).map(|(_, v)| v.clone()),
            None => g.places.pop_front(),
        })
    }
}

impl Field for bool {
    fn shape(names: &'static [&'static str], s: &mut Shape) {
        s.flags.extend(names);
    }
    fn read(names: &'static [&'static str], g: &mut Given) -> Result<Self, String> {
        Ok(names.iter().any(|n| g.flags.iter().any(|f| f == n)))
    }
}

/// Every argument that is left.
impl Field for Vec<String> {
    fn shape(_: &'static [&'static str], s: &mut Shape) {
        s.places += 19;
    }
    fn read(_: &'static [&'static str], g: &mut Given) -> Result<Self, String> {
        Ok(g.places.drain(..).collect())
    }
}

/// `--content F` once and `--file F` as often as needed, each with the `--name N` right after it.
impl Field for Vec<crate::AskedFile> {
    fn shape(names: &'static [&'static str], s: &mut Shape) {
        s.vals.extend(names);
        s.repeated.extend(["--file", "--name"]);
    }
    fn read(_: &'static [&'static str], g: &mut Given) -> Result<Self, String> {
        let mut files: Vec<crate::AskedFile> = vec![];
        let mut open = false;
        for (flag, v) in &g.vals {
            match flag.as_str() {
                "--file" | "--content" => {
                    files.push(crate::AskedFile { place: v.clone(), content: flag == "--content", name: None });
                    open = true;
                }
                "--name" => {
                    let last = files.last_mut().filter(|_| open).ok_or_else(|| refuse("usage: --name goes right after the --file or --content it names - see mu ask --help"))?;
                    last.name = Some(v.trim().to_string()).filter(|n| !n.is_empty());
                    open = false;
                }
                _ => open = false,
            }
        }
        Ok(files)
    }
}

fn looks_like_flag(a: &str) -> bool {
    a.len() > 1 && a.starts_with('-')
}

/// Parse against what the command takes. Unknown flags, missing values, repeated flags and extra arguments are refused.
pub fn parse<S: AsRef<str>>(args: &[S]) -> Result<Request, String> {
    let args: Vec<&str> = args.iter().map(AsRef::as_ref).collect();
    let a0 = args.first().copied().unwrap_or("");
    let Some(entry) = TABLE.iter().find(|e| args.starts_with(e.words)) else {
        return Err(refuse(match args.get(1) {
            _ if !TABLE.iter().any(|e| e.words[0] == a0) => format!("unknown command '{a0}'"),
            Some(a1) => format!("unknown {a0} subcommand '{a1}'"),
            None => format!("mu {a0} needs a subcommand"),
        }));
    };
    let mut shape = Shape::default();
    (entry.shape)(&mut shape);
    let mut g = Given::default();
    let mut it = args[entry.words.len()..].iter();
    while let Some(a) = it.next() {
        if shape.vals.contains(a) {
            let v = it.next().filter(|v| !shape.vals.contains(v) && !shape.flags.contains(v)).ok_or_else(|| refuse(format!("{a} needs a value - run mu {a0} --help")))?;
            if g.vals.iter().any(|(k, _)| k == a) && !shape.repeated.contains(a) {
                return Err(refuse(format!("{a} given twice")));
            }
            g.vals.push((a.to_string(), v.to_string()));
        } else if shape.flags.contains(a) {
            if g.flags.iter().any(|f| f == a) {
                return Err(refuse(format!("{a} given twice")));
            }
            g.flags.push(a.to_string());
        } else if looks_like_flag(a) {
            let allowed: Vec<&str> = shape.vals.iter().chain(&shape.flags).copied().collect();
            let allowed = if allowed.is_empty() { "none".to_string() } else { allowed.join(", ") };
            return Err(refuse(format!("unknown flag {a} (allowed: {allowed}) - run mu {a0} --help")));
        } else {
            if g.places.len() >= shape.places {
                return Err(refuse(format!("unexpected argument '{a}' - run mu {a0} --help")));
            }
            g.places.push_back(a.to_string());
        }
    }
    (entry.read)(&mut g)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::*;

    fn refused(a: &[&str]) -> bool {
        matches!(parse(a), Err(e) if e.starts_with('\u{2}'))
    }

    #[test]
    fn unknown_flags_refused() {
        for a in [&["status", "--bogus"][..], &["learn", "list", "--dir", "x"], &["action", "show", "r1", "-x"], &["respond", "r1", "--approve", "--recorded-by", "app"]] {
            assert!(refused(a), "{a:?}");
        }
        let e = parse(&["shutdown", "begin", "--now"]).unwrap_err();
        assert!(e.contains("(allowed: none)"), "{e}");
    }

    #[test]
    fn missing_values_refused() {
        assert!(refused(&["status", "--days"]));
        assert!(refused(&["action", "list", "--task", "--pending"]));
        assert!(refused(&["recurring", "add", "p", "--title", "--schedule", "daily"]));
    }

    #[test]
    fn repeats_extras_and_unknown_commands_refused() {
        for a in [
            &["respond", "r1", "--approve", "--sha", "a", "--sha", "b"][..],
            &["inbox", "--json", "--json"],
            &["action", "show", "r1", "r2"],
            &["shutdown", "begin", "now"],
            &["inbox", "x"],
            &["bogus"],
            &["recurring", "nope"],
            &["recurring"],
            &[],
            &["dashboard"],
            &["dashboard", "--watch"],
            &["merge", "o/r#1"],
            &["approve", "o/r#1"],
        ] {
            assert!(refused(a), "{a:?}");
        }
        assert_eq!(parse(&["recurring"]).unwrap_err(), refuse("mu recurring needs a subcommand"));
        assert_eq!(parse(&["recurring", "nope"]).unwrap_err(), refuse("unknown recurring subcommand 'nope'"));
        assert_eq!(parse(&["bogus", "x"]).unwrap_err(), refuse("unknown command 'bogus'"));
    }

    #[test]
    fn double_dash_is_refused() {
        assert!(refused(&["action", "clear", "r12", "--", "x"]));
        assert!(refused(&["status", "--", "x"]));
    }

    #[test]
    fn values_and_places() {
        let Request::ActionRequest(r) = parse(&["action", "request", "merge", "o/r#1"]).unwrap() else { panic!() };
        assert_eq!((r.operation.as_deref(), r.target.as_deref(), r.task), (Some("merge"), Some("o/r#1"), None));
        let Request::RecurringAdd(r) = parse(&["recurring", "add", "p", "--title", "R&D | x > y %PATH%", "--what", "-- dash"]).unwrap() else { panic!() };
        assert_eq!((r.title.as_deref(), r.what.as_deref()), (Some("R&D | x > y %PATH%"), Some("-- dash")));
        let Request::Attach(r) = parse(&["attach", "a", "--task", "p:p-1", "b"]).unwrap() else { panic!() };
        assert_eq!((r.files, r.task.as_deref()), (vec!["a".to_string(), "b".into()], Some("p:p-1")));
        assert!(!refused(&[&["attach"][..], &["f"; 19]].concat()) && refused(&[&["attach"][..], &["f"; 20]].concat()));
    }

    #[test]
    fn a_name_belongs_to_the_file_before_it() {
        let ask = |a: &[&str]| parse(&[&["ask", "p", "p-1"][..], a].concat());
        let Request::Ask(r) = ask(&["--file", "a", "--name", " A ", "--content", "b", "--file", "c"]).unwrap() else { panic!() };
        let file = |place: &str, content, name: Option<&str>| AskedFile { place: place.into(), content, name: name.map(String::from) };
        assert_eq!(r.files, [file("a", false, Some("A")), file("b", true, None), file("c", false, None)]);
        for bad in [&["--name", "A", "--file", "a"][..], &["--file", "a", "--name", "A", "--name", "B"], &["--file", "a", "--question", "Q?", "--name", "A"], &["--content", "a", "--content", "b"]] {
            assert!(ask(bad).is_err_and(|e| e.starts_with('\u{2}')), "{bad:?}");
        }
    }

    /// The table alone says what a command takes: the same flag twice in one, or two commands with the same words, is a mistake in it.
    #[test]
    fn the_table_is_sound() {
        for (i, e) in TABLE.iter().enumerate() {
            assert!(!TABLE[i + 1..].iter().any(|o| o.words.starts_with(e.words) || e.words.starts_with(o.words)), "{:?}", e.words);
            let mut s = Shape::default();
            (e.shape)(&mut s);
            let mut all = [s.vals, s.flags].concat();
            assert!(all.iter().all(|f| f.starts_with("--")), "{:?}", e.words);
            let n = all.len();
            all.sort_unstable();
            all.dedup();
            assert_eq!(all.len(), n, "{:?}", e.words);
        }
    }

    #[test]
    fn a_request_travels_as_json_and_a_field_nobody_knows_is_refused() {
        let r = parse(&["respond", "r1", "--approve"]).unwrap();
        let mut v = serde_json::to_value(&r).unwrap();
        assert_eq!(serde_json::from_value::<Request>(v.clone()).unwrap(), r);
        v["Respond"]["recorded_by"] = "app".into();
        assert!(serde_json::from_value::<Request>(v).is_err(), "a caller cannot say who recorded an answer");
        for never in ["AllowOnce", "Deny", "StartMu", "CloseMu"] {
            assert!(serde_json::from_value::<Request>(serde_json::json!({never: {}})).is_err());
        }
    }
}
