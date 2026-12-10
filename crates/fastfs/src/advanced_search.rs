//! Optional rg modes. The usual native scanner remains the fast path; captures,
//! PCRE2, transcoding and multiline storage are allocated only when requested.
use crate::native_scanner::CancelReader;
use crate::native_walker::{NativeWalkOptions, NativeWalker};
use crate::wire::Emitter;
use serde_json::{Value, json};
use std::collections::{BTreeMap, VecDeque};
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::time::Instant;

#[derive(Clone, Default)]
struct Options {
    pattern_stdin: bool,
    force_path: bool,
    initial_stats: [u64; 6],
    patterns: Vec<String>,
    roots: Vec<PathBuf>,
    globs: Vec<String>,
    types: Vec<String>,
    not_types: Vec<String>,
    type_defs: BTreeMap<String, Vec<String>>,
    n: bool,
    i: bool,
    smart: bool,
    fixed: bool,
    word: bool,
    line: bool,
    invert: bool,
    only: bool,
    multiline: bool,
    dotall: bool,
    pcre: bool,
    json: bool,
    files: bool,
    type_list: bool,
    count: bool,
    count_matches: bool,
    with_matches: bool,
    without_match: bool,
    quiet: bool,
    hidden: bool,
    no_ignore: bool,
    follow: bool,
    text: bool,
    before: usize,
    after: usize,
    max: Option<u64>,
    replace: Option<String>,
    encoding: Option<String>,
    explicit_roots: bool,
}

impl Options {
    fn parse(args: &[String]) -> Result<Self, String> {
        let mut o = Self {
            type_defs: builtin_types(),
            ..Self::default()
        };
        let mut positional = Vec::new();
        let mut supplied_patterns = false;
        let mut ended = false;
        let mut index = 0;
        while index < args.len() {
            let arg = args[index].as_str();
            if ended {
                positional.push(arg.to_owned());
                index += 1;
                continue;
            }
            let mut value = || -> Result<String, String> {
                index += 1;
                args.get(index)
                    .cloned()
                    .ok_or_else(|| format!("Missing value for {arg}"))
            };
            match arg {
                "--" => ended = true,
                "-n" | "--line-number" => o.n = true,
                "-i" | "--ignore-case" => {
                    o.i = true;
                    o.smart = false;
                }
                "-S" | "--smart-case" => {
                    o.smart = true;
                    o.i = false;
                }
                "-F" | "--fixed-strings" => o.fixed = true,
                "-w" | "--word-regexp" => o.word = true,
                "-x" | "--line-regexp" => o.line = true,
                "-v" | "--invert-match" => o.invert = true,
                "-o" | "--only-matching" => o.only = true,
                "-U" | "--multiline" => o.multiline = true,
                "--multiline-dotall" => o.dotall = true,
                "-P" | "--pcre2" => o.pcre = true,
                "--json" => o.json = true,
                "--files" => o.files = true,
                "--type-list" => o.type_list = true,
                "-c" | "--count" => {
                    o.count = true;
                    o.count_matches = false;
                }
                "--count-matches" => {
                    o.count_matches = true;
                    o.count = false;
                }
                "-l" | "--files-with-matches" => {
                    o.with_matches = true;
                    o.without_match = false;
                }
                "--files-without-match" => {
                    o.without_match = true;
                    o.with_matches = false;
                }
                "-q" | "--quiet" => o.quiet = true,
                "--hidden" => o.hidden = true,
                "--no-ignore" => o.no_ignore = true,
                "-L" | "--follow" => o.follow = true,
                "-a" | "--text" => o.text = true,
                "-z" | "--search-zip" => {} // Compression is detected automatically.
                "-e" | "--regexp" => {
                    supplied_patterns = true;
                    o.patterns.push(value()?);
                }
                "-f" | "--file" => {
                    supplied_patterns = true;
                    let path = value()?;
                    if path == "-" {
                        o.pattern_stdin = true;
                        index += 1;
                        continue;
                    }
                    let text =
                        std::fs::read_to_string(&path).map_err(|e| format!("{path}: {e}"))?;
                    o.patterns.extend(text.lines().map(str::to_owned));
                }
                "-g" | "--glob" => o.globs.push(value()?),
                "-t" | "--type" => o.types.push(value()?),
                "-T" | "--type-not" => o.not_types.push(value()?),
                "--type-add" => {
                    let spec = value()?;
                    let (name, pattern) = spec.split_once(':').ok_or("Expected TYPE:GLOB")?;
                    if name.is_empty() || pattern.is_empty() {
                        return Err("Expected TYPE:GLOB".into());
                    }
                    o.type_defs
                        .entry(name.into())
                        .or_default()
                        .push(pattern.into());
                }
                "-r" | "--replace" => o.replace = Some(value()?),
                "-E" | "--encoding" => o.encoding = Some(value()?),
                "-A" | "--after-context" => o.after = number(&value()?, arg)?,
                "-B" | "--before-context" => o.before = number(&value()?, arg)?,
                "-C" | "--context" => {
                    let n = number(&value()?, arg)?;
                    o.before = n;
                    o.after = n;
                }
                "-m" | "--max-count" => {
                    o.max = Some(value()?.parse().map_err(|_| "Invalid max-count")?)
                }
                "-" => positional.push(arg.into()),
                _ if arg.starts_with('-') => return Err(format!("Unknown rg option: {arg}")),
                _ => positional.push(arg.into()),
            }
            index += 1;
        }
        if !supplied_patterns && !o.files && !o.type_list {
            if positional.is_empty() {
                return Err("rg requires a pattern".into());
            }
            o.patterns.push(positional.remove(0));
        }
        o.explicit_roots = !positional.is_empty();
        o.roots = if positional.is_empty() {
            vec![".".into()]
        } else {
            positional.into_iter().map(PathBuf::from).collect()
        };
        for name in o.types.iter().chain(&o.not_types) {
            if name != "all" && !o.type_defs.contains_key(name) {
                return Err(format!(
                    "Unknown file type: {name}; use --type-add TYPE:GLOB"
                ));
            }
        }
        if o.json && (o.files || o.count || o.count_matches || o.with_matches || o.without_match) {
            return Err("--json cannot be combined with files or count modes".into());
        }
        if let Some(label) = &o.encoding
            && label != "auto"
            && label != "none"
            && encoding_rs::Encoding::for_label(label.as_bytes()).is_none()
        {
            return Err(format!("Unknown encoding: {label}"));
        }
        if o.count || o.count_matches || o.with_matches || o.without_match || o.quiet {
            o.before = 0;
            o.after = 0;
        }
        Ok(o)
    }

    fn accepts(&self, path: &Path) -> bool {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let matches = |kind: &str| {
            self.type_defs
                .iter()
                .filter(|(k, _)| kind == "all" || k.as_str() == kind)
                .any(|(_, patterns)| {
                    patterns
                        .iter()
                        .any(|p| crate::native_walker::glob_matches(p, &name))
                })
        };
        (self.types.is_empty() || self.types.iter().any(|t| matches(t)))
            && !self.not_types.iter().any(|t| matches(t))
    }
}

fn number(value: &str, flag: &str) -> Result<usize, String> {
    value
        .parse()
        .map_err(|_| format!("Invalid value for {flag}"))
}

fn builtin_types() -> BTreeMap<String, Vec<String>> {
    // Independently maintained language/glob mappings. Custom types are local
    // to the invocation and can be supplied without changing the code.
    [
        ("rust", "*.rs"),
        ("py", "*.py;*.pyi"),
        ("js", "*.js;*.mjs;*.cjs;*.jsx"),
        ("ts", "*.ts;*.tsx;*.mts;*.cts"),
        ("json", "*.json;*.jsonl;*.ndjson"),
        ("markdown", "*.md;*.markdown"),
        ("txt", "*.txt"),
        ("toml", "*.toml"),
        ("yaml", "*.yaml;*.yml"),
        ("xml", "*.xml;*.xsd;*.xsl"),
        ("html", "*.html;*.htm"),
        ("css", "*.css;*.scss;*.sass;*.less"),
        ("c", "*.c;*.h"),
        ("cpp", "*.cpp;*.hpp;*.cc;*.cxx;*.hxx;*.hh;*.h"),
        ("csharp", "*.cs"),
        ("java", "*.java"),
        ("go", "*.go"),
        ("ruby", "*.rb;*.rake;Gemfile;Rakefile"),
        ("php", "*.php"),
        ("swift", "*.swift"),
        ("kotlin", "*.kt;*.kts"),
        ("scala", "*.scala;*.sc"),
        ("lua", "*.lua"),
        ("perl", "*.pl;*.pm"),
        ("sh", "*.sh;*.bash;*.zsh"),
        ("powershell", "*.ps1;*.psm1;*.psd1"),
        ("sql", "*.sql"),
        ("docker", "Dockerfile;Dockerfile.*;*.dockerfile"),
        ("make", "Makefile;makefile;*.mk"),
        ("cmake", "CMakeLists.txt;*.cmake"),
        ("csv", "*.csv;*.tsv"),
        ("log", "*.log"),
        ("tex", "*.tex;*.sty;*.cls"),
        ("vue", "*.vue"),
        ("svelte", "*.svelte"),
        ("fsharp", "*.fs;*.fsx;*.fsi"),
        ("haskell", "*.hs;*.lhs"),
        ("elixir", "*.ex;*.exs"),
        ("erlang", "*.erl;*.hrl"),
        ("zig", "*.zig"),
        ("dart", "*.dart"),
        ("proto", "*.proto"),
        ("asm", "*.asm;*.s;*.S"),
    ]
    .into_iter()
    .map(|(name, globs)| (name.into(), globs.split(';').map(str::to_owned).collect()))
    .collect()
}

#[derive(Clone)]
enum Engine {
    Rust(regex::bytes::Regex),
    Pcre(pcre2::bytes::Regex),
}
#[derive(Clone)]
struct Hit {
    start: usize,
    end: usize,
    replacement: Option<Vec<u8>>,
}
impl Engine {
    fn build(o: &Options) -> Result<Self, String> {
        let pattern = o
            .patterns
            .iter()
            .map(|p| {
                if o.fixed {
                    regex::escape(p)
                } else {
                    format!("(?:{p})")
                }
            })
            .collect::<Vec<_>>()
            .join("|");
        let mut pattern = if o.patterns.is_empty() {
            "[^\\s\\S]".to_owned()
        } else {
            pattern
        };
        if o.word {
            pattern = if o.pcre {
                format!("(?<!\\w)(?:{pattern})(?!\\w)")
            } else {
                format!("\\b{{start-half}}(?:{pattern})\\b{{end-half}}")
            };
        }
        if o.line {
            pattern = format!("^(?:{pattern})\\r?$");
        }
        let insensitive =
            o.i || (o.smart && !o.patterns.iter().any(|p| p.chars().any(char::is_uppercase)));
        if o.pcre {
            pcre2::bytes::RegexBuilder::new()
                .caseless(insensitive)
                .multi_line(true)
                .crlf(true)
                .dotall(o.multiline && o.dotall)
                .ucp(true)
                .utf(true)
                .jit_if_available(true)
                .build(&pattern)
                .map(Self::Pcre)
                .map_err(|e| e.to_string())
        } else {
            if !o.multiline {
                crate::native_matcher::NativeMatcher::build(
                    &pattern,
                    crate::native_matcher::MatcherOptions {
                        text: o.text,
                        ..Default::default()
                    },
                )
                .map_err(|e| e.to_string())?;
            }
            regex::bytes::RegexBuilder::new(&pattern)
                .case_insensitive(insensitive)
                .multi_line(true)
                .crlf(true)
                .dot_matches_new_line(o.multiline && o.dotall)
                .build()
                .map(Self::Rust)
                .map_err(|e| e.to_string())
        }
    }
    fn first_hit(&self, bytes: &[u8], start: usize) -> Result<Vec<Hit>, String> {
        let range = match self {
            Self::Rust(regex) => regex.find_at(bytes, start).map(|m| (m.start(), m.end())),
            Self::Pcre(regex) => regex
                .find_at(bytes, start)
                .map_err(|e| e.to_string())?
                .map(|m| (m.start(), m.end())),
        };
        Ok(range
            .into_iter()
            .map(|(start, end)| Hit {
                start,
                end,
                replacement: None,
            })
            .collect())
    }
    fn hits(&self, bytes: &[u8], replace: Option<&str>) -> Result<Vec<Hit>, String> {
        match self {
            Self::Rust(regex) => Ok(regex
                .captures_iter(bytes)
                .map(|caps| {
                    let m = caps.get(0).unwrap();
                    let replacement = replace.map(|r| {
                        let mut expanded = Vec::new();
                        caps.expand(r.as_bytes(), &mut expanded);
                        expanded
                    });
                    Hit {
                        start: m.start(),
                        end: m.end(),
                        replacement,
                    }
                })
                .collect()),
            Self::Pcre(regex) => regex
                .captures_iter(bytes)
                .map(|caps| {
                    let caps = caps.map_err(|e| e.to_string())?;
                    let m = caps.get(0).unwrap();
                    let replacement = replace.map(|r| {
                        expand(r, |name| {
                            name.parse::<usize>()
                                .ok()
                                .and_then(|i| caps.get(i))
                                .or_else(|| caps.name(name))
                                .map(|m| m.as_bytes())
                        })
                    });
                    Ok(Hit {
                        start: m.start(),
                        end: m.end(),
                        replacement,
                    })
                })
                .collect(),
        }
    }
}

fn expand<'a>(replacement: &str, mut get: impl FnMut(&str) -> Option<&'a [u8]>) -> Vec<u8> {
    let b = replacement.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] != b'$' {
            out.push(b[i]);
            i += 1;
            continue;
        }
        i += 1;
        if b.get(i) == Some(&b'$') {
            out.push(b'$');
            i += 1;
            continue;
        }
        let braced = b.get(i) == Some(&b'{');
        if braced {
            i += 1;
        }
        let start = i;
        while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
            i += 1;
        }
        if start == i {
            out.push(b'$');
            if braced {
                out.push(b'{');
            }
            continue;
        }
        if braced {
            if b.get(i) != Some(&b'}') {
                out.extend_from_slice(&b[start - 2..i]);
                continue;
            }
            i += 1;
        }
        let end = if braced { i - 1 } else { i };
        if let Some(value) = get(&replacement[start..end]) {
            out.extend_from_slice(value);
        }
    }
    out
}

#[derive(Clone)]
struct Line {
    bytes: Vec<u8>,
    number: u64,
    offset: u64,
    hits: Vec<Hit>,
}
pub(crate) struct TextSearch {
    options: Options,
    engine: Engine,
    path: PathBuf,
    include_path: bool,
    before: VecDeque<Line>,
    after: usize,
    last: Option<u64>,
    number: u64,
    offset: u64,
    selected: u64,
    matches: u64,
    binary: bool,
    done: bool,
    begun: bool,
    multiline_bytes: Vec<u8>,
    start: Instant,
    printed: u64,
}
impl TextSearch {
    fn from_options(options: Options, path: PathBuf, include_path: bool) -> Result<Self, String> {
        let engine = Engine::build(&options)?;
        Ok(Self::from_engine(options, path, include_path, engine))
    }
    fn from_engine(options: Options, path: PathBuf, include_path: bool, engine: Engine) -> Self {
        Self {
            done: options.max == Some(0),
            options,
            engine,
            path,
            include_path,
            before: VecDeque::new(),
            after: 0,
            last: None,
            number: 1,
            offset: 0,
            selected: 0,
            matches: 0,
            binary: false,
            begun: false,
            multiline_bytes: Vec::new(),
            start: Instant::now(),
            printed: 0,
        }
    }
    pub(crate) fn new(args: &[String], emitter: &mut Emitter) -> Result<Option<Self>, ()> {
        let options = Options::parse(args).map_err(|message| {
            emitter.error("InvalidArgument", "InvalidArgument", message, None)
        })?;
        if options.explicit_roots
            && !options.roots.iter().any(|p| p == Path::new("-"))
            && !options.pattern_stdin
        {
            return Ok(None);
        }
        if options.files || options.type_list {
            return Ok(None);
        }
        let include = options.roots.iter().any(|p| p != Path::new("-")) && options.explicit_roots;
        Self::from_options(options, "<stdin>".into(), include)
            .map(Some)
            .map_err(|message| emitter.error("InvalidPattern", "InvalidArgument", message, None))
    }
    pub(crate) fn is_finished(&self) -> bool {
        self.done
    }
    pub(crate) fn push(&mut self, bytes: &[u8], emitter: &mut Emitter) {
        if self.done || emitter.is_stopped() {
            return;
        }
        if self.options.multiline || self.options.pattern_stdin {
            self.multiline_bytes.extend_from_slice(bytes);
            return;
        }
        for line in bytes.split_inclusive(|b| *b == b'\n') {
            if self.done || emitter.is_stopped() {
                break;
            }
            self.push_line(line, None, emitter);
        }
    }
    fn push_line(&mut self, bytes: &[u8], precomputed: Option<Vec<Hit>>, emitter: &mut Emitter) {
        if !self.options.text && bytes.contains(&0) {
            self.binary = true;
            self.done = true;
            return;
        }
        let raw = bytes.strip_suffix(b"\n").unwrap_or(bytes);
        let prefix = usize::from(self.number != 1);
        let mut contextual = Vec::with_capacity(prefix + bytes.len());
        if prefix != 0 {
            contextual.push(b'\n');
        }
        contextual.extend_from_slice(bytes);
        let need_all = self.options.only
            || self.options.json
            || self.options.count_matches
            || self.options.replace.is_some();
        let hits = match precomputed {
            Some(hits) => hits,
            None => match if need_all {
                self.engine
                    .hits(&contextual, self.options.replace.as_deref())
            } else {
                self.engine.first_hit(&contextual, prefix)
            } {
                Ok(hits) => hits
                    .into_iter()
                    .filter(|h| h.start >= prefix && h.end <= prefix + raw.len())
                    .map(|mut h| {
                        h.start -= prefix;
                        h.end -= prefix;
                        h
                    })
                    .collect(),
                Err(error) => {
                    emitter.error(
                        "SearchFailed",
                        "ReadError",
                        error,
                        Some(self.path.to_string_lossy().into_owned()),
                    );
                    self.done = true;
                    return;
                }
            },
        };
        let matched = if self.options.invert {
            hits.is_empty()
        } else {
            !hits.is_empty()
        };
        let line = Line {
            bytes: bytes.to_vec(),
            number: self.number,
            offset: self.offset,
            hits,
        };
        self.offset += bytes.len() as u64;
        self.number += 1;
        let limit_reached = self.options.max.is_some_and(|max| self.selected >= max);
        if matched && (!limit_reached || self.after > 0) {
            self.matches += if self.options.invert {
                1
            } else {
                line.hits.len() as u64
            };
            if !limit_reached {
                self.selected += 1;
            }
            if self.options.without_match {
                self.done = true;
                return;
            }
            emitter.search_matched = true;
            if self.options.quiet || self.options.with_matches {
                if self.options.with_matches && !self.options.quiet {
                    emitter.text(&self.path.to_string_lossy());
                }
                self.done = true;
                return;
            }
            if !self.options.count && !self.options.count_matches && !self.options.without_match {
                while let Some(before) = self.before.pop_front() {
                    self.emit_line(&before, false, emitter);
                }
                self.emit_line(&line, true, emitter);
            }
            self.after = if limit_reached {
                self.after.saturating_sub(1)
            } else {
                self.options.after
            };
        } else if self.after > 0 {
            if !self.options.count && !self.options.count_matches && !self.options.without_match {
                self.emit_line(&line, false, emitter);
            }
            self.after -= 1;
        }
        if self.options.before > 0 {
            self.before.push_back(line);
            while self.before.len() > self.options.before {
                self.before.pop_front();
            }
        }
        if self.options.max.is_some_and(|max| self.selected >= max) && self.after == 0 {
            self.done = true;
        }
    }
    fn begin_json(&mut self, emitter: &mut Emitter) {
        if self.begun {
            return;
        }
        self.begun = true;
        emitter.text(
            &json!({"type":"begin","data":{"path":data(self.path.to_string_lossy().as_bytes())}})
                .to_string(),
        );
    }
    fn emit_line(&mut self, line: &Line, matched: bool, emitter: &mut Emitter) {
        if self.last.is_some_and(|n| line.number <= n) {
            return;
        }
        if self.options.json {
            self.begin_json(emitter);
            let submatches: Vec<Value> = line.hits.iter().map(|h| json!({"match":data(&line.bytes[h.start..h.end]),"start":h.start,"end":h.end})).collect();
            self.output(
                &json!({"type":if matched {"match"} else {"context"},"data":{
                "path":data(self.path.to_string_lossy().as_bytes()),"lines":data(&line.bytes),
                "line_number":line.number,"absolute_offset":line.offset,"submatches":submatches}})
                .to_string(),
                emitter,
            );
        } else {
            if (self.options.before > 0 || self.options.after > 0)
                && self.last.is_some_and(|n| line.number > n + 1)
            {
                self.output("--", emitter);
            }
            if self.options.only && matched {
                for hit in &line.hits {
                    if hit.start != hit.end {
                        let bytes = hit
                            .replacement
                            .as_deref()
                            .unwrap_or(&line.bytes[hit.start..hit.end]);
                        self.output(&self.format(bytes, line.number, ':'), emitter);
                    }
                }
            } else if !self.options.only {
                let bytes = line.bytes.strip_suffix(b"\n").unwrap_or(&line.bytes);
                let replaced;
                let output = if self.options.replace.is_some() && matched {
                    replaced = replace_hits(bytes, &line.hits);
                    replaced.as_slice()
                } else {
                    bytes
                };
                let output = if line.bytes.ends_with(b"\r\n") {
                    output.strip_suffix(b"\r").unwrap_or(output)
                } else {
                    output
                };
                self.output(
                    &self.format(output, line.number, if matched { ':' } else { '-' }),
                    emitter,
                );
            }
        }
        self.last = Some(line.number);
    }
    fn format(&self, bytes: &[u8], number: u64, separator: char) -> String {
        let mut out = String::new();
        if self.include_path {
            out.push_str(&self.path.to_string_lossy());
            out.push(separator);
        }
        if self.options.n {
            out.push_str(&number.to_string());
            out.push(separator);
        }
        out.push_str(&String::from_utf8_lossy(bytes));
        out
    }
    fn output(&mut self, text: &str, emitter: &mut Emitter) {
        if emitter.text(text) {
            self.printed += text.len() as u64 + 1;
        }
    }
    pub(crate) fn finish(&mut self, emitter: &mut Emitter) {
        if self.options.pattern_stdin {
            let patterns = std::mem::take(&mut self.multiline_bytes);
            let mut options = self.options.clone();
            options.pattern_stdin = false;
            options.patterns.extend(
                String::from_utf8_lossy(&patterns)
                    .lines()
                    .map(str::to_owned),
            );
            run_options(options, emitter);
            self.done = true;
            return;
        }
        if self.options.multiline && !emitter.is_stopped() {
            self.scan_multiline(emitter);
        }
        if self.options.json && self.begun && !emitter.is_stopped() {
            let stats = self.stats();
            emitter.text(&json!({"type":"end","data":{"path":data(self.path.to_string_lossy().as_bytes()),"binary_offset":Value::Null,"stats":stats}}).to_string());
        }
        if !self.options.quiet && !emitter.is_stopped() {
            if self.options.without_match && self.selected == 0 && !self.binary {
                emitter.search_matched = true;
                emitter.text(&self.path.to_string_lossy());
            } else if self.options.count || self.options.count_matches {
                let count =
                    if self.options.count_matches || (self.options.count && self.options.only) {
                        self.matches
                    } else {
                        self.selected
                    };
                if count > 0 || self.path == Path::new("<stdin>") {
                    let text = if self.include_path {
                        format!("{}:{count}", self.path.to_string_lossy())
                    } else {
                        count.to_string()
                    };
                    emitter.text(&text);
                }
            }
        }
        self.done = true;
        if self.path == Path::new("<stdin>") {
            if self.options.explicit_roots && self.options.roots.iter().any(|p| p != Path::new("-"))
            {
                let mut options = self.options.clone();
                options.roots.retain(|p| p != Path::new("-"));
                options.force_path = true;
                options.initial_stats = [
                    1,
                    u64::from(self.selected > 0),
                    self.offset,
                    self.selected,
                    self.matches,
                    self.printed,
                ];
                run_options(options, emitter);
            } else if self.options.json && !emitter.is_stopped() {
                emitter.text(&json!({"type":"summary","data":{"elapsed_total":duration(self.start.elapsed()),"stats":self.stats()}}).to_string());
            }
        }
    }
    fn stats(&self) -> Value {
        let elapsed = self.start.elapsed();
        json!({"elapsed":{"secs":elapsed.as_secs(),"nanos":elapsed.subsec_nanos(),"human":format!("{}s",elapsed.as_secs_f64())},
            "searches":1,"searches_with_match":u64::from(self.selected > 0),"bytes_searched":self.offset,"bytes_printed":self.printed,"matched_lines":self.selected,"matches":self.matches})
    }
    fn scan_multiline(&mut self, emitter: &mut Emitter) {
        let bytes = std::mem::take(&mut self.multiline_bytes);
        if !self.options.text && bytes.contains(&0) {
            self.binary = true;
            return;
        }
        let hits = match self.engine.hits(&bytes, self.options.replace.as_deref()) {
            Ok(hits) => hits,
            Err(error) => {
                emitter.error("SearchFailed", "ReadError", error, None);
                return;
            }
        };
        let hits = hits
            .into_iter()
            .filter(|h| !(bytes.ends_with(b"\n") && h.start == bytes.len() && h.end == h.start))
            .collect::<Vec<_>>();
        // Emit each matching multiline span once, including surrounding complete
        // lines. Keep JSON submatch offsets relative to the emitted span.
        let mut lines = Vec::new();
        let mut offset = 0;
        for line in bytes.split_inclusive(|b| *b == b'\n') {
            lines.push((offset, line));
            offset += line.len();
        }
        if self.options.only && !self.options.invert && !self.options.json {
            for hit in &hits {
                if emitter.is_stopped() || self.options.max.is_some_and(|m| self.selected >= m) {
                    break;
                }
                if hit.start == hit.end {
                    continue;
                }
                self.selected += 1;
                self.matches += 1;
                emitter.search_matched = true;
                if self.options.quiet {
                    break;
                }
                if self.options.with_matches {
                    emitter.text(&self.path.to_string_lossy());
                    break;
                }
                if !self.options.count && !self.options.count_matches && !self.options.without_match
                {
                    let number =
                        1 + bytes[..hit.start].iter().filter(|b| **b == b'\n').count() as u64;
                    emitter.text(
                        &self.format(
                            hit.replacement
                                .as_deref()
                                .unwrap_or(&bytes[hit.start..hit.end]),
                            number,
                            ':',
                        ),
                    );
                }
            }
            self.offset = bytes.len() as u64;
            return;
        }
        // Multiline blocks may cover more than one physical line. Coalesce
        // overlapping blocks so replacements and JSON report the full match.
        let mut groups: Vec<(usize, usize, Vec<Hit>)> = Vec::new();
        for hit in hits {
            let start = lines
                .partition_point(|(offset, _)| *offset <= hit.start)
                .saturating_sub(1);
            let end = lines
                .partition_point(|(offset, _)| *offset < hit.end.max(hit.start + 1))
                .saturating_sub(1);
            if let Some((_, last, group)) = groups.last_mut()
                && start <= *last
            {
                *last = (*last).max(end);
                group.push(hit);
            } else {
                groups.push((start, end, vec![hit]));
            }
        }
        let mut index = 0;
        let mut group = 0;
        while index < lines.len() && !emitter.is_stopped() {
            if group < groups.len() && groups[group].0 == index && !self.options.invert {
                let (_, end, ref hits) = groups[group];
                let start_offset = lines[index].0;
                let end_offset = lines[end].0 + lines[end].1.len();
                let adjusted = hits
                    .iter()
                    .map(|h| Hit {
                        start: h.start - start_offset,
                        end: h.end - start_offset,
                        replacement: h.replacement.clone(),
                    })
                    .collect();
                self.push_line(&bytes[start_offset..end_offset], Some(adjusted), emitter);
                self.number += (end - index) as u64;
                index = end + 1;
                group += 1;
            } else {
                let matched = groups.iter().any(|(s, e, _)| *s <= index && index <= *e);
                self.push_line(
                    lines[index].1,
                    Some(if matched {
                        vec![Hit {
                            start: 0,
                            end: lines[index].1.len(),
                            replacement: None,
                        }]
                    } else {
                        vec![]
                    }),
                    emitter,
                );
                index += 1;
            }
            if self.done {
                break;
            }
        }
    }
}

fn replace_hits(bytes: &[u8], hits: &[Hit]) -> Vec<u8> {
    let mut result = Vec::new();
    let mut end = 0;
    for hit in hits {
        if hit.start < end || hit.end > bytes.len() {
            continue;
        }
        result.extend_from_slice(&bytes[end..hit.start]);
        result.extend_from_slice(
            hit.replacement
                .as_deref()
                .unwrap_or(&bytes[hit.start..hit.end]),
        );
        end = hit.end;
    }
    result.extend_from_slice(&bytes[end..]);
    result
}

fn data(bytes: &[u8]) -> Value {
    match std::str::from_utf8(bytes) {
        Ok(text) => json!({"text":text}),
        Err(_) => {
            // JSON requires Unicode; preserve arbitrary bytes in base64, rather
            // than silently replacing them as a human-readable printer would.
            const TABLE: &[u8] =
                b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
            let mut out = String::new();
            for b in bytes.chunks(3) {
                let n = ((b[0] as u32) << 16)
                    | ((b.get(1).copied().unwrap_or(0) as u32) << 8)
                    | b.get(2).copied().unwrap_or(0) as u32;
                for shift in [18, 12, 6, 0] {
                    let index = (n >> shift) & 63;
                    out.push(
                        if (shift == 6 && b.len() < 2) || (shift == 0 && b.len() < 3) {
                            '='
                        } else {
                            TABLE[index as usize] as char
                        },
                    );
                }
            }
            json!({"bytes":out})
        }
    }
}

pub(crate) fn run(args: &[String], emitter: &mut Emitter) {
    let options = match Options::parse(args) {
        Ok(o) => o,
        Err(e) => {
            emitter.error("InvalidArgument", "InvalidArgument", e, None);
            return;
        }
    };
    run_options(options, emitter);
}

fn run_options(options: Options, emitter: &mut Emitter) {
    if options.type_list {
        emitter.search_matched = !options.type_defs.is_empty();
        for (name, globs) in &options.type_defs {
            emitter.text(&format!("{name}: {}", globs.join(", ")));
        }
        return;
    }
    let engine = if options.files {
        None
    } else {
        match Engine::build(&options) {
            Ok(engine) => Some(engine),
            Err(error) => {
                emitter.error("InvalidPattern", "InvalidArgument", error, None);
                return;
            }
        }
    };
    let started = Instant::now();
    let mut totals = options.initial_stats;
    let roots: Vec<PathBuf> = options
        .roots
        .iter()
        .filter(|p| *p != Path::new("-"))
        .cloned()
        .collect();
    if roots.is_empty() {
        return;
    }
    let include = options.force_path || options.roots.len() > 1 || roots.iter().any(|p| p.is_dir());
    let walker = match NativeWalker::new(
        roots,
        NativeWalkOptions {
            hidden: options.hidden,
            no_ignore: options.no_ignore,
            follow_links: options.follow,
            globs: options.globs.clone(),
            current_dir: std::env::current_dir().ok(),
        },
    ) {
        Ok(w) => w,
        Err(e) => {
            emitter.error("InvalidGlob", "InvalidArgument", e.to_string(), None);
            return;
        }
    };
    for entry in walker.build() {
        if emitter.is_stopped() || (options.quiet && emitter.search_matched) {
            break;
        }
        let entry = match entry {
            Ok(e) => e,
            Err(e) => {
                emitter.error("WalkFailed", "ReadError", e.to_string(), None);
                continue;
            }
        };
        if !options.accepts(entry.path()) {
            continue;
        }
        if options.files {
            emitter.search_matched = true;
            if !options.quiet {
                emitter.text(&entry.path().to_string_lossy());
            }
            continue;
        }
        let cancellation = emitter.cancellation();
        let result = (|| -> Result<(), String> {
            let file = crate::search_platform::open_search_file(entry.filesystem_path(), true)
                .map_err(|e| e.to_string())?;
            let mut input = BufReader::with_capacity(
                64 * 1024,
                CancelReader::new(file, cancellation.as_deref()),
            );
            let kind = crate::compression::detect(input.fill_buf().map_err(|e| e.to_string())?)
                .or_else(|| crate::compression::by_extension(entry.filesystem_path()));
            let input: Box<dyn Read> = match kind {
                Some(k) => crate::compression::decoder(k, input).map_err(|e| e.to_string())?,
                None => Box::new(input),
            };
            let encoding = options
                .encoding
                .as_deref()
                .filter(|s| *s != "auto" && *s != "none")
                .and_then(|s| encoding_rs::Encoding::for_label(s.as_bytes()));
            let mut builder = encoding_rs_io::DecodeReaderBytesBuilder::new();
            builder
                .encoding(encoding)
                .utf8_passthru(true)
                .bom_override(true)
                .bom_sniffing(options.encoding.as_deref() != Some("none"));
            let mut reader = BufReader::with_capacity(
                64 * 1024,
                CancelReader::new(builder.build(input), cancellation.as_deref()),
            );
            let mut search = TextSearch::from_engine(
                options.clone(),
                entry.path().to_owned(),
                include,
                engine.as_ref().unwrap().clone(),
            );
            let mut line = Vec::new();
            if options.multiline {
                reader.read_to_end(&mut line).map_err(|e| e.to_string())?;
                search.push(&line, emitter);
            } else {
                while !search.done && !emitter.is_stopped() {
                    line.clear();
                    if reader
                        .read_until(b'\n', &mut line)
                        .map_err(|e| e.to_string())?
                        == 0
                    {
                        break;
                    }
                    search.push(&line, emitter);
                }
            }
            search.finish(emitter);
            totals[0] += 1;
            totals[1] += u64::from(search.selected > 0);
            totals[2] += search.offset;
            totals[3] += search.selected;
            totals[4] += search.matches;
            totals[5] += search.printed;
            Ok(())
        })();
        if let Err(error) = result
            && !emitter.is_stopped()
        {
            emitter.error(
                "SearchFailed",
                "ReadError",
                error,
                Some(entry.path().to_string_lossy().into_owned()),
            );
        }
    }
    if options.json && !emitter.is_stopped() {
        let elapsed = duration(started.elapsed());
        emitter.text(&json!({"type":"summary","data":{"elapsed_total":elapsed,"stats":{
            "elapsed":elapsed,"searches":totals[0],"searches_with_match":totals[1],
            "bytes_searched":totals[2],"bytes_printed":totals[5],"matched_lines":totals[3],"matches":totals[4]}}}).to_string());
    }
}

fn duration(elapsed: std::time::Duration) -> Value {
    json!({"secs":elapsed.as_secs(),"nanos":elapsed.subsec_nanos(),"human":format!("{}s",elapsed.as_secs_f64())})
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::c_void;

    extern "system" fn record(data: *const u8, length: usize, context: *mut c_void) -> i32 {
        // SAFETY: Emitter supplies a live payload and the tests retain the vec.
        let bytes = unsafe { std::slice::from_raw_parts(data, length) };
        let records = unsafe { &mut *context.cast::<Vec<String>>() };
        if bytes.first() != Some(&2) || bytes.len() < 5 {
            return 0;
        }
        let count = u32::from_le_bytes(bytes[1..5].try_into().unwrap());
        let mut offset = 5;
        for _ in 0..count {
            if offset + 4 > bytes.len() {
                return 1;
            }
            let len = u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap()) as usize;
            offset += 4;
            if offset + len > bytes.len() {
                return 1;
            }
            records.push(String::from_utf8_lossy(&bytes[offset..offset + len]).into_owned());
            offset += len;
        }
        0
    }

    fn text(args: &[&str], records: &[&[u8]]) -> Vec<String> {
        let args = crate::search_args::normalize(
            &args.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>(),
        );
        let options = Options::parse(&args).unwrap();
        let mut search = TextSearch::from_options(options, "<stdin>".into(), false).unwrap();
        let mut output = Vec::new();
        let mut emitter = Emitter::new(record, (&mut output as *mut Vec<String>).cast(), None);
        for record in records {
            search.push(record, &mut emitter);
        }
        search.finish(&mut emitter);
        emitter.finish();
        output
    }

    #[test]
    fn capture_output_counts_and_replacements() {
        assert_eq!(
            text(&["-o", "foo"], &[b"foo foo\n", b"no\n"]),
            ["foo", "foo"]
        );
        assert_eq!(text(&["-co", "foo"], &[b"foo foo\n"]), ["2"]);
        assert_eq!(
            text(&["-or", "n=$1", r"(\d+)"], &[b"abc 12 34\n"]),
            ["n=12", "n=34"]
        );
        assert_eq!(text(&["-v", "foo"], &[b"foo\n", b"bar\n"]), ["bar"]);
    }

    #[test]
    fn captures_keep_file_anchors_crlf_and_empty_lines() {
        assert_eq!(text(&["-o", r"\Afoo"], &[b"foo\n", b"foo\n"]), ["foo"]);
        assert!(text(&["-o", r"foo\z"], &[b"foo\n", b"foo\n"]).is_empty());
        assert_eq!(text(&["-o", r"foo\z"], &[b"bar\n", b"foo"]), ["foo"]);
        assert_eq!(text(&["-v", r"^$"], &[b"\n", b"foo\r\n"]), ["foo"]);
        assert_eq!(text(&["-o", r"foo$"], &[b"foo\r\n"]), ["foo"]);
    }

    #[test]
    fn pcre_lookarounds_backreferences_and_named_groups() {
        assert_eq!(
            text(&["-P", "-o", r"(?<=foo)bar"], &[b"foobar\n", b"bar\n"]),
            ["bar"]
        );
        assert_eq!(
            text(&["-P", "-o", r"(foo)\1"], &[b"foofoo\n", b"foo\n"]),
            ["foofoo"]
        );
        assert_eq!(
            text(
                &["-P", "-r", "${word}!", r"(?<word>foo)(?=bar)"],
                &[b"foobar\n"]
            ),
            ["foo!bar"]
        );
    }

    #[test]
    fn multiline_json_and_byte_encoding() {
        assert_eq!(
            text(&["-U", "-o", r"first\nsecond"], &[b"first\n", b"second\n"]),
            ["first\nsecond"]
        );
        let rows = text(&["--json", "foo"], &[b"before\n", b"foo foo\n"]);
        let rows = rows
            .iter()
            .map(|r| serde_json::from_str::<Value>(r).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(rows.last().unwrap()["type"], "summary");
        assert_eq!(rows.last().unwrap()["data"]["stats"]["matches"], 2);
        assert_eq!(rows[1]["data"]["absolute_offset"], 7);
        assert_eq!(data(b"\xff\x00")["bytes"], "/wA=");
    }

    #[test]
    fn type_selection_is_independent_of_glob_selection() {
        let args = ["--files", "-t", "rust"].map(str::to_owned);
        let o = Options::parse(&args).unwrap();
        assert!(o.accepts(Path::new("file.rs")));
        assert!(!o.accepts(Path::new("file.py")));
        let o = Options::parse(
            &["--files", "--type-add", "custom:*.foo", "-t", "custom"].map(str::to_owned),
        )
        .unwrap();
        assert!(o.accepts(Path::new("file.foo")));
    }
}
