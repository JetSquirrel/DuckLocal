//! Zero-dependency deterministic property-testing harness for DuckLocal's
//! historical bug-regression properties.
//!
//! Provides:
//! - Deterministic `SplitMix64` PRNG (overrideable via `DUCKLOCAL_PROPTEST_SEED`)
//! - Structured generators (UTF-8/CJK/emoji, SQL fragments, typos, temporal values)
//! - Generic `Shrink` trait + greedy shrinking loop for minimal counterexamples
//! - Isolated `Sandbox` for CLI tests and persistent `LspSession` for high-throughput
//!   LSP property testing

use std::fmt::Debug;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::time::Duration;

use serde_json::{json, Value};

/// Deterministic SplitMix64 PRNG.
#[derive(Clone, Debug)]
pub struct Rng {
    state: u64,
}

impl Rng {
    pub fn seeded(seed: u64) -> Self {
        Self { state: seed }
    }

    pub fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    pub fn gen_bool(&mut self) -> bool {
        (self.next_u64() & 1) == 1
    }

    pub fn gen_range_usize(&mut self, lo: usize, hi_exclusive: usize) -> usize {
        assert!(lo < hi_exclusive);
        lo + (self.next_u64() as usize) % (hi_exclusive - lo)
    }

    pub fn gen_range_i64(&mut self, lo: i64, hi_inclusive: i64) -> i64 {
        assert!(lo <= hi_inclusive);
        let span = (hi_inclusive as i128 - lo as i128 + 1) as u128;
        let offset = (self.next_u64() as u128) % span;
        (lo as i128 + offset as i128) as i64
    }

    pub fn choose<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        assert!(!items.is_empty());
        &items[self.gen_range_usize(0, items.len())]
    }

    /// Generate a random identifier `[a-z][a-z0-9_]{min..max}` that is safe as a
    /// `.dash` block/column name and avoids DuckDB/dash reserved words by prefixing.
    pub fn gen_ident(&mut self, prefix: &str, min_tail: usize, max_tail: usize) -> String {
        const CHARS: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789_";
        let len = self.gen_range_usize(min_tail, max_tail + 1);
        let mut out = String::with_capacity(prefix.len() + len);
        out.push_str(prefix);
        for _ in 0..len {
            out.push(*self.choose(CHARS) as char);
        }
        out
    }

    /// Generate a random Unicode string mixing ASCII, CJK, accented Latin, and
    /// 4-byte emoji (UTF-16 surrogate pairs).
    pub fn gen_unicode_string(&mut self, max_chars: usize) -> String {
        const POOL: &[char] = &[
            'a', 'z', '0', '_', ' ', '-', '.', ':', '/', '\\', '\'', '"', '$', '#', '{', '}', '[',
            ']', '(', ')', ';', '\t', 'é', 'ü', 'ñ', 'α', 'β', '数', '码', '配', '件', '订', '单',
            '🦆', '📊', '🔥', '🚀',
        ];
        let len = self.gen_range_usize(0, max_chars + 1);
        let mut out = String::new();
        for _ in 0..len {
            out.push(*self.choose(POOL));
        }
        out
    }

    /// Mutate `word` by 1 edit (adjacent swap, single substitution, deletion, or
    /// insertion) such that the result differs from `word`.
    pub fn gen_single_typo(&mut self, word: &str) -> String {
        let chars: Vec<char> = word.chars().collect();
        if chars.len() < 2 {
            return format!("{word}x");
        }
        // Prefer transpositions 40% of the time to thoroughly exercise BUG-040.
        let mode = self.gen_range_usize(0, 10);
        if mode < 4 {
            // Adjacent transposition of two distinct neighboring chars.
            let mut candidates: Vec<usize> = (0..chars.len() - 1)
                .filter(|&i| chars[i] != chars[i + 1])
                .collect();
            if !candidates.is_empty() {
                let idx = *self.choose(&candidates);
                let mut mutated = chars.clone();
                mutated.swap(idx, idx + 1);
                let s: String = mutated.into_iter().collect();
                if s != word {
                    return s;
                }
            }
            candidates.clear();
        }
        if mode < 7 && chars.len() >= 4 {
            // Delete one char.
            let idx = self.gen_range_usize(0, chars.len());
            let mut mutated = chars;
            mutated.remove(idx);
            return mutated.into_iter().collect();
        }
        if mode < 9 {
            // Substitute one char with a different ASCII letter.
            let idx = self.gen_range_usize(0, chars.len());
            let mut mutated = chars;
            let replacement = if mutated[idx] == 'q' { 'x' } else { 'q' };
            mutated[idx] = replacement;
            return mutated.into_iter().collect();
        }
        // Insert one char.
        let idx = self.gen_range_usize(0, chars.len() + 1);
        let mut mutated = chars;
        mutated.insert(idx, 'x');
        mutated.into_iter().collect()
    }
}

/// Deterministic trait for shrinking failing counterexamples to minimal cases.
pub trait Shrink: Clone + Debug {
    fn shrink(&self) -> Vec<Self>;
}

impl Shrink for bool {
    fn shrink(&self) -> Vec<Self> {
        if *self {
            vec![false]
        } else {
            vec![]
        }
    }
}

impl Shrink for usize {
    fn shrink(&self) -> Vec<Self> {
        let mut out = Vec::new();
        if *self > 0 {
            out.push(0);
            let half = *self / 2;
            if half > 0 {
                out.push(half);
            }
            if *self - 1 != half && *self - 1 != 0 {
                out.push(*self - 1);
            }
        }
        out
    }
}

impl Shrink for i64 {
    fn shrink(&self) -> Vec<Self> {
        let mut out = Vec::new();
        if *self == 0 {
            return out;
        }
        out.push(0);
        if *self < 0 {
            if let Some(pos) = self.checked_neg() {
                out.push(pos);
            }
        }
        let half = *self / 2;
        if half != 0 && half != *self {
            out.push(half);
        }
        let step = if *self > 0 { *self - 1 } else { *self + 1 };
        if step != 0 && step != half {
            out.push(step);
        }
        out
    }
}

impl Shrink for i32 {
    fn shrink(&self) -> Vec<Self> {
        (*self as i64)
            .shrink()
            .into_iter()
            .filter_map(|v| i32::try_from(v).ok())
            .collect()
    }
}

impl Shrink for u32 {
    fn shrink(&self) -> Vec<Self> {
        (*self as usize)
            .shrink()
            .into_iter()
            .filter_map(|v| u32::try_from(v).ok())
            .collect()
    }
}

impl Shrink for u8 {
    fn shrink(&self) -> Vec<Self> {
        (*self as usize)
            .shrink()
            .into_iter()
            .filter_map(|v| u8::try_from(v).ok())
            .collect()
    }
}

impl Shrink for String {
    fn shrink(&self) -> Vec<Self> {
        let chars: Vec<char> = self.chars().collect();
        if chars.is_empty() {
            return vec![];
        }
        let mut out = Vec::new();
        out.push(String::new());
        if chars.len() > 1 {
            let mid = chars.len() / 2;
            out.push(chars[..mid].iter().collect());
            out.push(chars[mid..].iter().collect());
        }
        // Drop single characters (up to 16 evenly spaced positions so huge strings stay fast).
        let stride = (chars.len() / 16).max(1);
        for i in (0..chars.len()).step_by(stride) {
            let mut copy = chars.clone();
            copy.remove(i);
            out.push(copy.into_iter().collect());
        }
        // Simplify non-'a' characters toward 'a' for first few positions.
        for i in (0..chars.len()).take(8) {
            if chars[i] != 'a' {
                let mut copy = chars.clone();
                copy[i] = 'a';
                out.push(copy.into_iter().collect());
            }
        }
        out
    }
}

impl<T: Shrink> Shrink for Vec<T> {
    fn shrink(&self) -> Vec<Self> {
        if self.is_empty() {
            return vec![];
        }
        let mut out = Vec::new();
        out.push(Vec::new());
        if self.len() > 1 {
            let mid = self.len() / 2;
            out.push(self[..mid].to_vec());
            out.push(self[mid..].to_vec());
        }
        let stride = (self.len() / 16).max(1);
        for i in (0..self.len()).step_by(stride) {
            let mut copy = self.clone();
            copy.remove(i);
            out.push(copy);
        }
        for i in (0..self.len()).take(8) {
            for shrunk in self[i].shrink().into_iter().take(4) {
                let mut copy = self.clone();
                copy[i] = shrunk;
                out.push(copy);
            }
        }
        out
    }
}

impl<A: Shrink, B: Shrink> Shrink for (A, B) {
    fn shrink(&self) -> Vec<Self> {
        let mut out = Vec::new();
        for a in self.0.shrink() {
            out.push((a, self.1.clone()));
        }
        for b in self.1.shrink() {
            out.push((self.0.clone(), b));
        }
        out
    }
}

impl<A: Shrink, B: Shrink, C: Shrink> Shrink for (A, B, C) {
    fn shrink(&self) -> Vec<Self> {
        let mut out = Vec::new();
        for a in self.0.shrink() {
            out.push((a, self.1.clone(), self.2.clone()));
        }
        for b in self.1.shrink() {
            out.push((self.0.clone(), b, self.2.clone()));
        }
        for c in self.2.shrink() {
            out.push((self.0.clone(), self.1.clone(), c));
        }
        out
    }
}

impl<A: Shrink, B: Shrink, C: Shrink, D: Shrink> Shrink for (A, B, C, D) {
    fn shrink(&self) -> Vec<Self> {
        let mut out = Vec::new();
        for a in self.0.shrink() {
            out.push((a, self.1.clone(), self.2.clone(), self.3.clone()));
        }
        for b in self.1.shrink() {
            out.push((self.0.clone(), b, self.2.clone(), self.3.clone()));
        }
        for c in self.2.shrink() {
            out.push((self.0.clone(), self.1.clone(), c, self.3.clone()));
        }
        for d in self.3.shrink() {
            out.push((self.0.clone(), self.1.clone(), self.2.clone(), d));
        }
        out
    }
}

/// Deterministic FNV-1a hash of the property name to derive a unique default seed
/// per property (overrideable via `DUCKLOCAL_PROPTEST_SEED`).
pub fn seed_for(name: &str) -> u64 {
    if let Ok(raw) = std::env::var("DUCKLOCAL_PROPTEST_SEED") {
        if let Ok(parsed) = raw.parse::<u64>() {
            return parsed;
        }
    }
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in name.bytes() {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash ^ 0xD0CC_10CA_1202_6120
}

#[derive(Debug)]
pub struct FailureReport<T> {
    pub property: String,
    pub seed: u64,
    pub case_index: usize,
    pub total_cases: usize,
    pub shrink_steps: usize,
    pub original: T,
    pub minimal: T,
    pub error: String,
}

/// Run `cases` generated inputs through `pred`, shrinking any failure to a
/// minimal counterexample. Returns `Err(FailureReport)` on failure.
pub fn try_check_property<T: Shrink>(
    name: &str,
    cases: usize,
    seed: u64,
    mut gen: impl FnMut(&mut Rng, usize) -> T,
    mut pred: impl FnMut(&T) -> Result<(), String>,
) -> Result<(), FailureReport<T>> {
    const MAX_SHRINK_STEPS: usize = 128;
    let mut rng = Rng::seeded(seed);
    for case_index in 0..cases {
        let input = gen(&mut rng, case_index);
        if let Err(mut err) = pred(&input) {
            let original = input.clone();
            let mut minimal = input;
            let mut shrink_steps = 0usize;
            while shrink_steps < MAX_SHRINK_STEPS {
                let mut improved = false;
                for candidate in minimal.shrink() {
                    if let Err(candidate_err) = pred(&candidate) {
                        minimal = candidate;
                        err = candidate_err;
                        shrink_steps += 1;
                        improved = true;
                        break;
                    }
                }
                if !improved {
                    break;
                }
            }
            return Err(FailureReport {
                property: name.to_string(),
                seed,
                case_index,
                total_cases: cases,
                shrink_steps,
                original,
                minimal,
                error: err,
            });
        }
    }
    Ok(())
}

/// Assert that a property holds across `cases` generated inputs, panicking with
/// a rich seed + shrunk counterexample report on failure.
pub fn check_property<T: Shrink>(
    name: &str,
    cases: usize,
    gen: impl FnMut(&mut Rng, usize) -> T,
    pred: impl FnMut(&T) -> Result<(), String>,
) {
    let seed = seed_for(name);
    if let Err(report) = try_check_property(name, cases, seed, gen, pred) {
        panic!(
            "\n[proptest FAILED] property={} seed={} case={}/{} shrink_steps={}\n  original: {:?}\n  minimal counterexample: {:?}\n  error: {}\n  reproduce with: DUCKLOCAL_PROPTEST_SEED={}\n",
            report.property,
            report.seed,
            report.case_index + 1,
            report.total_cases,
            report.shrink_steps,
            report.original,
            report.minimal,
            report.error,
            report.seed
        );
    }
}

/// Isolated temporary workspace for running the real `ducklocal` binary.
pub struct Sandbox {
    pub root: PathBuf,
    pub home: PathBuf,
}

impl Sandbox {
    pub fn new(tag: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target/proptest-sandboxes")
            .join(format!(
                "{tag}-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
        let home = root.join("home");
        std::fs::create_dir_all(&home).unwrap();
        Self { root, home }
    }

    pub fn write(&self, rel: &str, contents: impl AsRef<[u8]>) -> PathBuf {
        let path = self.root.join(rel);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(&path, contents).unwrap();
        path
    }

    pub fn run(&self, args: &[&str], input: Option<&[u8]>) -> Output {
        self.run_in(&self.root, args, input)
    }

    pub fn run_in(&self, cwd: &Path, args: &[&str], input: Option<&[u8]>) -> Output {
        let mut child = Command::new(env!("CARGO_BIN_EXE_ducklocal"))
            .args(args)
            .current_dir(cwd)
            .env("HOME", &self.home)
            .env("USERPROFILE", &self.home)
            .env("XDG_CONFIG_HOME", &self.home)
            .env("XDG_DATA_HOME", &self.home)
            .env("DUCKLOCAL_DATA_DIR", &self.home)
            .env("DUCKLOCAL_CACHE_DIR", &self.home)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("ducklocal binary spawns");
        if let Some(bytes) = input {
            child.stdin.take().unwrap().write_all(bytes).unwrap();
        }
        drop(child.stdin.take());
        let output = child.wait_with_output().expect("ducklocal exits");
        let leaked: Vec<_> = std::fs::read_dir(&self.home)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert!(
            leaked.is_empty(),
            "CLI wrote files into isolated data/cache dir {:?}: {:?} (args={:?})",
            self.home,
            leaked,
            args
        );
        output
    }

    pub fn query_json(&self, sql: &str) -> Result<Value, String> {
        let out = self.run(&["query", "--sql", sql], None);
        if !out.status.success() {
            return Err(format!(
                "query failed (code={:?}): {}",
                out.status.code(),
                String::from_utf8_lossy(&out.stderr)
            ));
        }
        serde_json::from_slice(&out.stdout).map_err(|e| {
            format!(
                "invalid JSON stdout: {e} ({})",
                String::from_utf8_lossy(&out.stdout)
            )
        })
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        if let Err(err) = std::fs::remove_dir_all(&self.root) {
            if !std::thread::panicking() && err.kind() != std::io::ErrorKind::NotFound {
                eprintln!(
                    "warning: failed to remove proptest sandbox {}: {err}",
                    self.root.display()
                );
            }
        }
    }
}

/// Persistent `ducklocal lsp` session capable of evaluating hundreds of
/// generated `.dash` documents, diagnostics, completions, hovers, and
/// go-to-definition queries per second.
pub struct LspSession {
    child: Child,
    stdin: Option<ChildStdin>,
    inbox: Receiver<Value>,
    next_id: i64,
    version: i64,
}

impl LspSession {
    pub fn spawn(database: Option<&Path>) -> Self {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_ducklocal"));
        cmd.arg("lsp");
        if let Some(db) = database {
            cmd.arg("--database").arg(db);
        }
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("ducklocal lsp spawns");
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            while let Some(msg) = read_lsp_frame(&mut reader) {
                if tx.send(msg).is_err() {
                    break;
                }
            }
        });
        let mut session = Self {
            child,
            stdin: Some(stdin),
            inbox: rx,
            next_id: 2,
            version: 1,
        };
        session.send(json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {"processId": null, "capabilities": {}},
        }));
        let _ = session.recv_response(1).expect("initialize response");
        session.send(json!({"jsonrpc": "2.0", "method": "initialized", "params": {}}));
        session
    }

    fn send(&mut self, message: Value) {
        let body = message.to_string();
        let stdin = self.stdin.as_mut().expect("LSP stdin open");
        write!(stdin, "Content-Length: {}\r\n\r\n{}", body.len(), body)
            .and_then(|_| stdin.flush())
            .expect("write LSP frame");
    }

    fn recv(&self) -> Result<Value, String> {
        self.inbox
            .recv_timeout(Duration::from_secs(15))
            .map_err(|_| "LSP server did not answer within 15s (crashed or hung)".to_string())
    }

    fn recv_response(&self, id: i64) -> Result<Value, String> {
        loop {
            let msg = self.recv()?;
            if msg.get("id").and_then(Value::as_i64) == Some(id) {
                return Ok(msg);
            }
        }
    }

    fn recv_diagnostics(&self) -> Result<Vec<Value>, String> {
        loop {
            let msg = self.recv()?;
            if msg.get("method").and_then(Value::as_str) == Some("textDocument/publishDiagnostics")
            {
                return Ok(msg["params"]["diagnostics"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default());
            }
        }
    }

    pub fn open_and_diagnose(&mut self, uri: &str, text: &str) -> Result<Vec<Value>, String> {
        self.version = 1;
        self.send(json!({
            "jsonrpc": "2.0",
            "method": "textDocument/didOpen",
            "params": {
                "textDocument": {
                    "uri": uri,
                    "languageId": "dash",
                    "version": self.version,
                    "text": text,
                },
            },
        }));
        self.recv_diagnostics()
    }

    pub fn change_and_diagnose(&mut self, uri: &str, text: &str) -> Result<Vec<Value>, String> {
        self.version += 1;
        self.send(json!({
            "jsonrpc": "2.0",
            "method": "textDocument/didChange",
            "params": {
                "textDocument": {"uri": uri, "version": self.version},
                "contentChanges": [{"text": text}],
            },
        }));
        self.recv_diagnostics()
    }

    pub fn complete(&mut self, uri: &str, line: u32, character: u32) -> Result<Value, String> {
        let id = self.next_id;
        self.next_id += 1;
        self.send(json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "textDocument/completion",
            "params": {
                "textDocument": {"uri": uri},
                "position": {"line": line, "character": character},
            },
        }));
        self.recv_response(id)
    }

    pub fn hover(&mut self, uri: &str, line: u32, character: u32) -> Result<Value, String> {
        let id = self.next_id;
        self.next_id += 1;
        self.send(json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "textDocument/hover",
            "params": {
                "textDocument": {"uri": uri},
                "position": {"line": line, "character": character},
            },
        }));
        self.recv_response(id)
    }

    pub fn definition(&mut self, uri: &str, line: u32, character: u32) -> Result<Value, String> {
        let id = self.next_id;
        self.next_id += 1;
        self.send(json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "textDocument/definition",
            "params": {
                "textDocument": {"uri": uri},
                "position": {"line": line, "character": character},
            },
        }));
        self.recv_response(id)
    }
}

impl Drop for LspSession {
    fn drop(&mut self) {
        self.stdin.take();
        if !matches!(self.child.try_wait(), Ok(Some(_))) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

fn read_lsp_frame(reader: &mut BufReader<ChildStdout>) -> Option<Value> {
    let mut length = None;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).ok()? == 0 {
            return None;
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        if let Some(value) = trimmed.strip_prefix("Content-Length:") {
            length = value.trim().parse::<usize>().ok();
        }
    }
    let mut body = vec![0u8; length?];
    reader.read_exact(&mut body).ok()?;
    serde_json::from_slice(&body).ok()
}
