use crate::{
    cli::{Record, decode_event},
    dispatch,
    wire::Emitter,
};
use serde_json::{Map, Value, json};
use std::{
    ffi::c_void,
    io,
    path::Path,
    sync::{Arc, atomic::AtomicBool},
};

const DEFAULT_LINES: u64 = 1000;
const MAX_LINES: u64 = 100_000;
const MAX_BYTES: usize = 256 * 1024;
const NAMES: [&str; 5] = ["ls", "find", "cat", "sed", "rg"];

// One definition for both the published schema and request validation.
#[derive(Clone, Copy)]
enum Arg {
    Text,
    Flag,
    Int(u64, u64),
    Kind,
}
impl Arg {
    fn schema(self) -> Value {
        match self {
            Self::Text => json!({"type":"string"}),
            Self::Flag => json!({"type":"boolean"}),
            Self::Int(min, max) => json!({"type":"integer","minimum":min,"maximum":max}),
            Self::Kind => json!({"type":"string","enum":["f","d","l"]}),
        }
    }
    fn accepts(self, v: &Value) -> bool {
        match self {
            Self::Text => v.as_str().is_some_and(|s| !s.contains('\0')),
            Self::Flag => v.is_boolean(),
            Self::Int(a, b) => v.as_u64().is_some_and(|n| (a..=b).contains(&n)),
            Self::Kind => matches!(v.as_str(), Some("f" | "d" | "l")),
        }
    }
}

struct Tool {
    name: &'static str,
    description: &'static str,
    required: &'static [&'static str],
    fields: &'static [(&'static str, Arg)],
}
const COMMON: &[(&str, Arg)] = &[("path", Arg::Text), ("limit", Arg::Int(1, MAX_LINES))];

fn tool(name: &str) -> Option<Tool> {
    use Arg::*;
    let (name, description, required, fields): (_, _, &[_], &[_]) = match name {
        "ls" => (
            "ls",
            "List paths in a directory (defaults to .).",
            &[][..],
            &[("all", Flag), ("recursive", Flag)][..],
        ),
        "find" => (
            "find",
            "Recursively find paths by basename (name supports * and ?; type is f, d or l).",
            &[][..],
            &[("name", Text), ("type", Kind)][..],
        ),
        "cat" => ("cat", "Read lines of a text file.", &["path"][..], &[][..]),
        "sed" => (
            "sed",
            "Read a 1-based, inclusive line range. Examples: 10p, 10,20p or 10,$p.",
            &["path", "range"][..],
            &[("range", Text)][..],
        ),
        "rg" => (
            "rg",
            "Search files for a regex, with line numbers. Set fixed for a literal pattern.",
            &["pattern"][..],
            &[
                ("pattern", Text),
                ("fixed", Flag),
                ("context", Int(0, 1000)),
                ("glob", Text),
                ("ignoreCase", Flag),
                ("filesWithMatches", Flag),
                ("hidden", Flag),
            ][..],
        ),
        _ => return None,
    };
    Some(Tool {
        name,
        description,
        required,
        fields,
    })
}

impl Tool {
    fn fields(&self) -> impl Iterator<Item = &(&'static str, Arg)> {
        COMMON.iter().chain(self.fields)
    }
    fn spec(&self) -> Value {
        let mut props: Map<_, _> = self
            .fields()
            .map(|(k, v)| (k.to_string(), v.schema()))
            .collect();
        props.get_mut("limit").unwrap()["description"] = json!(
            "Stop after this many output records (default 1000). There is also a 256 KiB text budget."
        );
        json!({"name":self.name,"description":self.description,
            "annotations":{"readOnlyHint":true},
            "inputSchema":{"type":"object","properties":props,"required":self.required,"additionalProperties":false}})
    }
    fn prepare(&self, args: &Map<String, Value>) -> Result<Call, String> {
        for k in self.required {
            if !args.contains_key(*k) {
                return Err(format!("Missing argument: {k}"));
            }
        }
        for (k, v) in args {
            let (_, ty) = self
                .fields()
                .find(|(name, _)| *name == k)
                .ok_or_else(|| format!("Unknown {} argument: {k}", self.name))?;
            if !ty.accepts(v) {
                return Err(format!("Invalid value for {k}; expected {}", ty.schema()));
            }
        }
        let text = |k: &str| args.get(k).and_then(Value::as_str);
        let flag = |k: &str| args.get(k).and_then(Value::as_bool) == Some(true);
        let path = text("path").unwrap_or(".");
        if path.is_empty() {
            return Err("path must not be empty".into());
        }
        // Treat every path as a filesystem operand, never an option or stdin.
        let path = if path.starts_with('-') {
            format!("./{path}")
        } else {
            path.to_owned()
        };
        let mut argv = Vec::new();
        match self.name {
            "ls" => {
                if flag("all") {
                    argv.push("-a".into());
                }
                if flag("recursive") {
                    argv.push("-R".into());
                }
            }
            "find" => {
                if let Some(s) = text("name") {
                    argv.extend(["-name".into(), s.into()]);
                }
                if let Some(s) = text("type") {
                    argv.extend(["-type".into(), s.into()]);
                }
            }
            "cat" => {}
            "sed" => {
                argv.extend(["-n".into(), "--".into(), text("range").unwrap().into()]);
            }
            "rg" => {
                argv.push("-n".into());
                for (k, s) in [
                    ("fixed", "-F"),
                    ("ignoreCase", "-i"),
                    ("filesWithMatches", "-l"),
                    ("hidden", "--hidden"),
                ] {
                    if flag(k) {
                        argv.push(s.into());
                    }
                }
                if let Some(n) = args.get("context") {
                    argv.extend(["-C".into(), n.to_string()]);
                }
                if let Some(s) = text("glob") {
                    argv.extend(["-g".into(), s.into()]);
                }
                argv.extend(["-e".into(), text("pattern").unwrap().into(), "--".into()]);
            }
            _ => unreachable!(),
        }
        argv.push(path);
        Ok(Call {
            name: self.name,
            argv,
            limit: args
                .get("limit")
                .and_then(Value::as_u64)
                .unwrap_or(DEFAULT_LINES) as usize,
        })
    }
}

pub(super) fn list() -> Value {
    json!({"tools":NAMES.map(|name| tool(name).unwrap().spec())})
}
pub(super) fn known(name: &str) -> bool {
    NAMES.contains(&name)
}
pub(super) fn prepare(name: &str, args: &Map<String, Value>) -> Result<Call, String> {
    tool(name).ok_or("Unknown tool")?.prepare(args)
}
pub(super) fn error(msg: impl Into<String>) -> Value {
    json!({"isError":true,"content":[{"type":"text","text":msg.into()}]})
}

#[cfg(windows)]
fn local_operand(path: &Path) -> bool {
    use std::path::{Component, Prefix};
    !path.components().any(|c| match c {
        Component::Prefix(p) => !matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)),
        Component::Normal(s) => {
            // DOS devices are special even with a directory or an extension.
            let name = s.to_str().unwrap_or_default();
            let base = name
                .split('.')
                .next()
                .unwrap_or("")
                .trim_end_matches(' ')
                .to_ascii_uppercase();
            name.contains(':')
                || matches!(
                    &base[..],
                    "CON" | "NUL" | "AUX" | "PRN" | "CONIN$" | "CONOUT$"
                )
                || base
                    .strip_prefix("COM")
                    .or_else(|| base.strip_prefix("LPT"))
                    .is_some_and(|s| {
                        matches!(
                            s,
                            "0" | "1"
                                | "2"
                                | "3"
                                | "4"
                                | "5"
                                | "6"
                                | "7"
                                | "8"
                                | "9"
                                | "¹"
                                | "²"
                                | "³"
                        )
                    })
        }
        _ => false,
    })
}
#[cfg(not(windows))]
fn local_operand(_: &Path) -> bool {
    true
}

pub(super) struct Call {
    name: &'static str,
    argv: Vec<String>,
    limit: usize,
}
struct Capture {
    text: String,
    lines: usize,
    remaining: usize,
    limited: bool,
    failed: bool,
}
impl Capture {
    fn append(&mut self, bytes: &[u8]) -> io::Result<()> {
        let n = (MAX_BYTES - self.text.len()).min(bytes.len());
        let prefix = match std::str::from_utf8(&bytes[..n]) {
            Ok(text) => text,
            Err(e) if n != bytes.len() && e.error_len().is_none() => {
                std::str::from_utf8(&bytes[..e.valid_up_to()]).map_err(io::Error::other)?
            }
            Err(e) => return Err(io::Error::other(e)),
        };
        self.text.push_str(prefix);
        self.limited |= n != bytes.len();
        Ok(())
    }
    fn event(&mut self, bytes: &[u8]) -> io::Result<bool> {
        decode_event(bytes, |record| {
            if self.lines != 0 {
                self.append(b"\n")?;
            }
            match record {
                Record::Line(s) => self.append(s)?,
                Record::Error { path, message } => {
                    self.failed = true;
                    self.append(b"fastfs: ")?;
                    if let Some(s) = path {
                        self.append(s)?;
                        self.append(b": ")?;
                    }
                    self.append(message)?;
                }
            }
            self.lines += 1;
            self.remaining -= 1;
            self.limited |= self.remaining == 0 || self.text.len() == MAX_BYTES;
            Ok(!self.limited)
        })
    }
}
extern "system" fn capture(ptr: *const u8, len: usize, ctx: *mut c_void) -> i32 {
    // dispatch invokes callbacks synchronously on the emitting thread; state
    // and data both outlive this call, including when rg has native workers.
    let (out, data) = unsafe {
        (
            &mut *ctx.cast::<Capture>(),
            std::slice::from_raw_parts(ptr, len),
        )
    };
    match out.event(data) {
        Ok(more) => i32::from(!more),
        Err(_) => {
            out.failed = true;
            1
        }
    }
}
impl Call {
    pub(super) fn run(self, cancel: Arc<AtomicBool>) -> Value {
        // stdin is the protocol transport. Never open a FIFO, console or
        // named-pipe operand as a text file: a blocking OS read would not see
        // an MCP cancellation or EOF. Missing operands keep native diagnostics.
        let path = Path::new(self.argv.last().expect("prepared call has a path"));
        if !local_operand(path) {
            return error("Only local filesystem paths are supported by FastFs MCP");
        }
        if let Ok(metadata) = std::fs::metadata(path)
            && !(metadata.is_file() || (metadata.is_dir() && !matches!(self.name, "cat" | "sed")))
        {
            return error("Expected a regular file (or a directory for ls, find or rg)");
        }
        let mut out = Capture {
            text: String::new(),
            lines: 0,
            remaining: self.limit,
            limited: false,
            failed: false,
        };
        let mut em = Emitter::new(capture, (&mut out as *mut Capture).cast(), Some(cancel));
        dispatch(self.name, &self.argv, &mut em);
        em.finish();
        let mut content = vec![json!({"type":"text","text":out.text})];
        if out.limited {
            content.push(
                json!({"type":"text","text":"Output limit reached; more results may exist."}),
            );
        }
        json!({"content":content,"isError":out.failed || em.error_count != 0})
    }
}
