//! Short JSON envelope. Kill lists and full id lists stay off stdout.

use std::io::{self, Write};
use std::path::Path;

use crate::json::{self, Value};

pub const SCHEMA_VERSION: i64 = 2;

#[derive(Clone, Debug)]
pub struct Envelope {
    pub ok: bool,
    pub command: String,
    pub summary: String,
    pub next: String,
    pub next_call: Option<Vec<String>>,
    pub extra: Vec<(String, Value)>,
}

impl Envelope {
    pub fn new(
        ok: bool,
        command: &str,
        summary: impl Into<String>,
        next: impl Into<String>,
    ) -> Envelope {
        Envelope {
            ok,
            command: command.to_string(),
            summary: summary.into(),
            next: next.into(),
            next_call: None,
            extra: Vec::new(),
        }
    }

    pub fn with_extra(mut self, key: &str, value: Value) -> Envelope {
        self.extra.push((key.to_string(), value));
        self
    }

    pub fn to_value(&self, home: &str) -> Value {
        let shown = shown_paths(&self.extra, home, cfg!(windows));
        let mut entries = vec![
            ("schemaVersion".to_string(), Value::Int(SCHEMA_VERSION)),
            ("ok".to_string(), Value::Bool(self.ok)),
            ("command".to_string(), Value::String(self.command.clone())),
            (
                "summary".to_string(),
                Value::String(scrub_prose(&self.summary, home, &shown)),
            ),
            (
                "next".to_string(),
                Value::String(scrub_prose(&self.next, home, &shown)),
            ),
            (
                "nextCall".to_string(),
                match &self.next_call {
                    None => Value::Null,
                    Some(argv) => Value::object(vec![(
                        "argv",
                        Value::Array(
                            slash_paths(argv, cfg!(windows))
                                .into_iter()
                                .map(Value::String)
                                .collect(),
                        ),
                    )]),
                },
            ),
        ];
        for (key, value) in &self.extra {
            let value = match path_field(key, value, home, cfg!(windows)) {
                Some(path) => path,
                None => scrub_value(value, home, kept_verbatim(key)),
            };
            entries.push((key.clone(), value));
        }
        Value::Object(entries)
    }

    pub fn render(&self, home: &str) -> String {
        json::stringify(&self.to_value(home))
    }
}

/// Windows paths in a `nextCall` argv, written with `/`. Rust joins with `\`, so a path an agent
/// passed as `C:/work` came back as `C:/work\out\mutants`: mixed, and each `\` costs a JSON
/// escape. Windows accepts `/`. Only a value that is a Windows path changes: one that starts with
/// a drive (`C:\`, `C:/`) or `.\`. A suite command is never touched.
pub fn slash_paths(argv: &[String], windows: bool) -> Vec<String> {
    let mut out = Vec::with_capacity(argv.len());
    let mut previous = "";
    for arg in argv {
        let command_text = matches!(
            previous,
            "--suite-command" | "--build" | "--test-name-pattern"
        );
        if windows && !command_text && looks_like_windows_path(arg) {
            out.push(arg.replace('\\', "/"));
        } else {
            out.push(arg.clone());
        }
        previous = arg;
    }
    out
}

fn looks_like_windows_path(text: &str) -> bool {
    let bytes = text.as_bytes();
    let drive = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/');
    drive || text.starts_with(".\\") || text.starts_with("..\\")
}

/// Fields that hold the path of a file or folder a command wrote, for a tool to open as given.
const PATH_FIELDS: &[&str] = &["full", "results", "resultFile", "fullList"];

/// A path field as printed. On Windows it keeps the real home folder (no Windows tool opens
/// `~\...`) and uses `/` throughout, which Windows accepts: Rust joins with `\`, so a package
/// passed as `C:/work` came back as `C:/work\.probatio\diff`. Elsewhere the home is `~`, as in
/// the rest of the envelope. None: not a path field.
fn path_field(key: &str, value: &Value, home: &str, windows: bool) -> Option<Value> {
    let Value::String(path) = value else {
        return None;
    };
    if !PATH_FIELDS.contains(&key) {
        return None;
    }
    if windows {
        let path = path.strip_prefix(r"\\?\").unwrap_or(path);
        return Some(Value::String(path.replace('\\', "/")));
    }
    Some(Value::String(scrub(path, home)))
}

/// Windows: each path field's value as written by the command, and as printed. The same path in
/// `summary` or `next` is printed the same way, so it opens as given there too.
fn shown_paths(extra: &[(String, Value)], home: &str, windows: bool) -> Vec<(String, String)> {
    if !windows {
        return Vec::new();
    }
    let mut shown: Vec<(String, String)> = extra
        .iter()
        .filter_map(|(key, value)| {
            let raw = value.as_str().filter(|raw| !raw.is_empty())?;
            let printed = path_field(key, value, home, windows)?;
            Some((raw.to_string(), printed.as_str()?.to_string()))
        })
        .collect();
    // A longer path first, so one that starts with another is kept whole.
    shown.sort_by_key(|(raw, _)| std::cmp::Reverse(raw.len()));
    shown
}

/// `scrub`, except that the paths in `shown` are printed as their fields print them.
fn scrub_prose(text: &str, home: &str, shown: &[(String, String)]) -> String {
    let Some(((raw, printed), rest)) = shown.split_first() else {
        return scrub(text, home);
    };
    text.split(raw.as_str())
        .map(|piece| scrub_prose(piece, home, rest))
        .collect::<Vec<_>>()
        .join(printed)
}

/// The home folder to scrub. Windows sets `USERPROFILE`, and `HOME` only under Git Bash or MSYS.
pub fn home_dir() -> String {
    match std::env::var("HOME") {
        Ok(home) if !home.is_empty() && (cfg!(not(windows)) || Path::new(&home).is_absolute()) => {
            home
        }
        _ if cfg!(windows) => std::env::var("USERPROFILE").unwrap_or_default(),
        _ => String::new(),
    }
}

pub fn scrub(text: &str, home: &str) -> String {
    let mut scrubbed = if home.is_empty() {
        text.to_string()
    } else {
        let mut s = text.replace(home, "~");
        if cfg!(windows) {
            // An agent may pass the same folder with forward slashes.
            let forward = home.replace('\\', "/");
            if forward != home {
                s = s.replace(&forward, "~");
            }
        }
        s
    };
    scrubbed = crate::output_redact::redact_secrets_and_tags(&scrubbed);
    scrubbed
}

/// `nextCall` and `suiteCommand` are run as written, so a home path in them stays real.
fn kept_verbatim(key: &str) -> bool {
    key == "nextCall" || key == "suiteCommand"
}

fn scrub_value(value: &Value, home: &str, keep: bool) -> Value {
    if keep {
        return value.clone();
    }
    match value {
        Value::String(text) => Value::String(scrub(text, home)),
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|item| scrub_value(item, home, false))
                .collect(),
        ),
        Value::Object(entries) => Value::Object(
            entries
                .iter()
                .map(|(key, item)| {
                    let keep_child = kept_verbatim(key);
                    (key.clone(), scrub_value(item, home, keep_child))
                })
                .collect(),
        ),
        other => other.clone(),
    }
}

/// Write every byte, then flush. Callers exit only after this returns.
pub fn write_all_flush(mut writer: impl Write, bytes: &[u8]) -> io::Result<()> {
    writer.write_all(bytes)?;
    writer.flush()
}

pub fn render_text(envelope: &Envelope, human: bool) -> String {
    let home = crate::envelope::home_dir();
    if !human {
        return envelope.render(&home);
    }
    let value = envelope.to_value(&home);
    let summary = value.get("summary").and_then(Value::as_str).unwrap_or("");
    let next = value.get("next").and_then(Value::as_str).unwrap_or("");
    let mut lines = vec![summary.to_string(), next.to_string()];
    if let Some(Value::Array(items)) = value.get("nextCall").and_then(|item| item.get("argv")) {
        let words = items
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(" ");
        if !words.is_empty() {
            lines.push(format!("next call: probatio {words}"));
        }
    }
    format!(
        "{}\n",
        lines
            .into_iter()
            .filter(|line| !line.is_empty())
            .collect::<Vec<_>>()
            .join("\n")
    )
}

pub fn emit(envelope: &Envelope) -> i32 {
    emit_with(envelope, false)
}

pub fn emit_with(envelope: &Envelope, human: bool) -> i32 {
    emit_with_options(envelope, human, true)
}

/// Emit `envelope` honoring compact-by-default (`<= 4 KB` unless `verbose == true`) for
/// non-human JSON output when large envelopes would overflow inline agent context budgets.
pub fn emit_with_options(envelope: &Envelope, human: bool, verbose: bool) -> i32 {
    let rendered = if human || verbose {
        render_text(envelope, human)
    } else {
        let home = crate::envelope::home_dir();
        let value = envelope.to_value(&home);
        let full = json::stringify(&value);
        if full.len() <= 4096 {
            full
        } else {
            let dense = json::stringify_compact(&value);
            if dense.len() < 4096 {
                format!("{dense}\n")
            } else {
                let compact = crate::conventions::compact_value(
                    value,
                    false,
                    crate::conventions::DEFAULT_COMPACT_BYTES,
                );
                format!("{}\n", json::stringify_compact(&compact))
            }
        }
    };
    let mut stdout = io::stdout().lock();
    if write_all_flush(&mut stdout, rendered.as_bytes()).is_err() {
        return 1;
    }
    drop(stdout);
    if envelope.ok {
        0
    } else {
        1
    }
}

pub fn read_text(path: &Path) -> Option<String> {
    std::fs::read_to_string(path).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::fs::File;
    #[cfg(unix)]
    use std::io::Read;
    #[cfg(unix)]
    use std::os::unix::io::FromRawFd;
    #[cfg(unix)]
    use std::thread;

    #[cfg(unix)]
    unsafe extern "C" {
        fn pipe(fds: *mut i32) -> i32;
    }

    #[cfg(unix)]
    #[test]
    fn large_envelope_survives_a_pipe() {
        let mut envelope = Envelope::new(true, "schema", "short", "x".repeat(2_000_000));
        envelope.extra.push(("finished".into(), Value::Int(1)));
        let bytes = envelope.render("");
        let mut fds = [0i32; 2];
        assert_eq!(unsafe { pipe(fds.as_mut_ptr()) }, 0);
        let mut reader = unsafe { File::from_raw_fd(fds[0]) };
        let mut writer = unsafe { File::from_raw_fd(fds[1]) };
        let handle = thread::spawn(move || {
            let mut got = String::new();
            reader.read_to_string(&mut got).unwrap();
            got
        });
        write_all_flush(&mut writer, bytes.as_bytes()).unwrap();
        drop(writer);
        let got = handle.join().unwrap();
        let value = json::parse(&got).unwrap();
        let (version, ok, summary, next, next_call) = json::envelope_fields(&value).unwrap();
        assert_eq!(version, 2);
        assert!(ok);
        assert_eq!(summary, "short");
        assert_eq!(next.len(), 2_000_000);
        assert_eq!(next_call, Value::Null);
        assert!(value.get("notStarted").is_none());
        assert!(value.get("kills").is_none());
    }

    #[test]
    fn home_is_scrubbed_outside_next_call() {
        let mut envelope = Envelope::new(false, "mutate.run", "see /Users/ada/proj", "next");
        envelope.next_call = Some(vec![
            "mutate".into(),
            "run".into(),
            "--package".into(),
            "/Users/ada/proj".into(),
        ]);
        let rendered = envelope.render("/Users/ada");
        assert!(rendered.contains("~/proj"));
        assert!(rendered.contains("\"/Users/ada/proj\""));
        assert!(!rendered.contains("see /Users/ada/proj"));
    }

    #[test]
    fn a_windows_next_call_uses_forward_slashes_and_leaves_the_suite_alone() {
        let argv: Vec<String> = [
            "mutate",
            "run",
            "--package",
            r"C:/work\app",
            "--out",
            r"C:\work\app\.probatio\run",
            "--suite-command",
            r"C:\py\python.exe -c 'print(1)'",
            "--tests",
            r".\names.txt",
        ]
        .iter()
        .map(|item| item.to_string())
        .collect();
        let slashed = slash_paths(&argv, true);
        assert_eq!(slashed[3], "C:/work/app");
        assert_eq!(slashed[5], "C:/work/app/.probatio/run");
        assert_eq!(slashed[7], argv[7]);
        assert_eq!(slashed[9], "./names.txt");
        assert_eq!(slash_paths(&argv, false), argv);
    }

    /// The result file a reply names opens as given on Windows: no `~`, no mixed slashes.
    #[test]
    fn a_windows_result_path_keeps_its_home_and_uses_one_slash() {
        let home = r"C:\Users\ada";
        let given = r"C:/Users/ada/proj\.probatio\diff\survivors.json";
        let windows = path_field("resultFile", &Value::String(given.into()), home, true).unwrap();
        assert_eq!(
            windows.as_str(),
            Some("C:/Users/ada/proj/.probatio/diff/survivors.json")
        );
        let verbatim = path_field(
            "fullList",
            &Value::String(r"\\?\C:\Users\ada\p\survivors.json".into()),
            home,
            true,
        )
        .unwrap();
        assert_eq!(verbatim.as_str(), Some("C:/Users/ada/p/survivors.json"));
        let elsewhere = path_field(
            "resultFile",
            &Value::String("/Users/ada/proj/.probatio/diff/survivors.json".into()),
            "/Users/ada",
            false,
        )
        .unwrap();
        assert_eq!(
            elsewhere.as_str(),
            Some("~/proj/.probatio/diff/survivors.json")
        );
        assert!(path_field("summary", &Value::String(given.into()), home, true).is_none());
        // The same path in `next` is printed as the field prints it; another home path is `~`.
        let extra = vec![("resultFile".to_string(), Value::String(given.into()))];
        let shown = shown_paths(&extra, home, true);
        assert_eq!(
            scrub_prose(
                &format!("Rows are in {given}; see C:\\Users\\ada\\x."),
                home,
                &shown
            ),
            "Rows are in C:/Users/ada/proj/.probatio/diff/survivors.json; see ~\\x."
        );
        assert!(shown_paths(&extra, home, false).is_empty());
        if cfg!(windows) {
            let rendered = Envelope::new(true, "mutate.diff", "s", "n")
                .with_extra("resultFile", Value::String(given.into()))
                .render(home);
            assert!(
                rendered.contains("\"C:/Users/ada/proj/.probatio/diff/survivors.json\""),
                "{rendered}"
            );
        }
    }

    #[test]
    fn a_suite_command_keeps_its_home_path() {
        let envelope = Envelope::new(false, "mutate.run", "red in /Users/ada/proj", "next")
            .with_extra(
                "suiteCommand",
                Value::String("sh '/Users/ada/proj/run.sh'".into()),
            );
        let rendered = envelope.render("/Users/ada");
        assert!(
            rendered.contains("sh '/Users/ada/proj/run.sh'"),
            "{rendered}"
        );
        assert!(rendered.contains("red in ~/proj"), "{rendered}");
    }
}
