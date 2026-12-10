//! Code health above the lint floor — native Hotspot + Antipat engines.
//!
//! Port of the profconfig ~/bin python tools (2026-09-29), embedded so
//! `repo lint` carries the whole loop with no external binaries. Each check
//! still records state (`~/.cache/repo/codehealth/<repo-key>.json`) and marks
//! genuinely new entries, but it ALWAYS prints every current finding — a
//! repeat scan re-shows the same issues instead of a misleading "no new
//! findings". A suppressed backlog is invisible debt: a gate that says
//! "no new findings" while 82 remain is not a gate. Exits 0 on findings —
//! report, never block. Findings ride `RunResult` stdout with `report: true`
//! so run.rs prints them despite the ✓.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Instant;

use regex::Regex;

use crate::run::RunResult;
use crate::search::index::fnv1a64;

/// Branch-keyword density per language — the complexity proxy.
const BRANCH: &[(&str, &str)] = &[
    (".rs", r"\bif\b|\bmatch\b|\bfor\b|\bwhile\b|&&|\|\||\?[^.]"),
    (".py", r"\bif\b|\belif\b|\bfor\b|\bwhile\b|\band\b|\bor\b"),
    (
        ".ts",
        r"\bif\b|\belse\b|\bfor\b|\bwhile\b|\bcase\b|&&|\|\||\?\?",
    ),
    (
        ".tsx",
        r"\bif\b|\belse\b|\bfor\b|\bwhile\b|\bcase\b|&&|\|\||\?\?",
    ),
    (
        ".js",
        r"\bif\b|\belse\b|\bfor\b|\bwhile\b|\bcase\b|&&|\|\||\?\?",
    ),
    (
        ".jsx",
        r"\bif\b|\belse\b|\bfor\b|\bwhile\b|\bcase\b|&&|\|\||\?\?",
    ),
    (".go", r"\bif\b|\bfor\b|\bswitch\b|\bcase\b|&&|\|\|"),
    (".sh", r"\bif\b|\bfor\b|\bwhile\b|\bcase\b|&&|\|\|"),
];

/// Anti-pattern packs: (lang, rule, severity, regex). The codified residue of
/// bugs fixed by hand — extend the packs, not the prose. This is the single
/// source of truth merged from the retired ~/bin/antipat Python tool.
const PACKS: &[(&str, &str, &str, &str)] = &[
    ("rust", "unwrap-in-src", "warn", r"\.unwrap\(\)"),
    ("rust", "expect-in-src", "info", r"\.expect\("),
    ("rust", "ignored-result", "info", r"\blet _ ="),
    (
        "rust",
        "dbg-todo-macro",
        "warn",
        r"\b(dbg!|todo!|unimplemented!)",
    ),
    ("rust", "blocking-sleep", "warn", r"std::thread::sleep"),
    ("rust", "unsafe-block", "warn", r"\bunsafe\s*\{"),
    (
        "rust",
        "unsafe-primitive",
        "warn",
        r"\b(transmute|from_raw_parts|get_unchecked)\b",
    ),
    (
        "rust",
        "panic-macro",
        "warn",
        r"\b(panic!|unreachable!|assert!|assert_eq!|assert_ne!)",
    ),
    (
        "rust",
        "numeric-as-cast",
        "info",
        r"\bas\s+(u8|u16|u32|u64|u128|usize|i8|i16|i32|i64|i128|isize|f32|f64)\b",
    ),
    ("ts", "any-escape-hatch", "warn", r": any\b|as any\b"),
    ("ts", "console-log", "info", r"\bconsole\.(log|debug)\("),
    ("ts", "eval", "error", r"\beval\("),
    ("ts", "loose-eq-null", "warn", r"[!===]\s*null\b"),
    ("ts", "non-null-assertion", "warn", r"[A-Za-z0-9_\]]!\."),
    ("ts", "ts-suppression", "info", r"@ts-(ignore|expect-error)"),
    ("py", "bare-except", "error", r"except\s*:"),
    ("py", "type-ignore", "info", r"#\s*type:\s*ignore"),
    (
        "py",
        "mutable-default",
        "warn",
        r"def \w+\([^)]*=\s*(\[\]|\{\})",
    ),
    ("py", "assert-in-src", "warn", r"^\s*assert\s"),
    ("go", "panic-non-main", "warn", r"\bpanic\("),
    (
        "go",
        "blank-error-assign",
        "warn",
        r"^\s*_\s*=\s*\w+\.(Do|Exec|Query|Close)\(",
    ),
    ("swift", "force-unwrap", "warn", r"[A-Za-z0-9_\]]!\."),
    ("swift", "force-try-cast", "warn", r"\b(try!|as!)"),
    ("kotlin", "double-bang", "warn", r"\b[A-Za-z_]\w*!!"),
    ("kotlin", "lateinit", "info", r"\blateinit\b"),
];

/// Extension → pack language.
const EXT_LANG: &[(&str, &str)] = &[
    (".rs", "rust"),
    (".ts", "ts"),
    (".tsx", "ts"),
    (".js", "ts"),
    (".jsx", "ts"),
    (".mjs", "ts"),
    (".py", "py"),
    (".go", "go"),
    (".swift", "swift"),
    (".kt", "kotlin"),
    (".kts", "kotlin"),
];

fn rx(pattern: &'static str) -> &'static Regex {
    static CACHE: OnceLock<HashMap<&'static str, Regex>> = OnceLock::new();
    CACHE
        .get_or_init(|| {
            let mut m = HashMap::new();
            for (_, _, _, p) in PACKS {
                m.insert(*p, Regex::new(p).expect("static pack regex"));
            }
            for (_, p) in BRANCH {
                m.entry(*p)
                    .or_insert_with(|| Regex::new(p).expect("static branch regex"));
            }
            m
        })
        .get(pattern)
        .expect("pattern present in cache")
}

fn ignore(pattern: &'static str) -> &'static Regex {
    static CACHE: OnceLock<HashMap<&'static str, Regex>> = OnceLock::new();
    CACHE
        .get_or_init(|| {
            HashMap::from([
                (
                    "hotspot",
                    Regex::new(
                        r"(^|/)(target|node_modules|dist|vendor|\.git|coverage|\.next|build)(/|$)|(Cargo\.lock|package-lock\.json|pnpm-lock\.yaml|\.snap$)",
                    )
                    .unwrap(),
                ),
            ])
        })
        .get(pattern)
        .unwrap()
}

/// Directories antipat never descends into: build/vendor trees, plus
/// test trees (findings inside tests are noise the lint floor owns;
/// inline #[cfg(test)] modules are excluded separately in the scanner).
const ANTIPAT_PRUNE_DIRS: &[&str] = &[
    "target",
    "node_modules",
    "dist",
    "vendor",
    ".git",
    ".next",
    "coverage",
    "tests",
    "test",
    "benches",
    "bench",
    "examples",
    "example",
    "__tests__",
    "testdata",
];

/// Files larger than this are not read by the scanner (same cap as the
/// search-index discovery walker).
const MAX_SCAN_BYTES: u64 = 1024 * 1024;

// ---------------------------------------------------------------------------
// state — ~/.cache/repo/codehealth/<repo-key>.json, machine-local cache
// ---------------------------------------------------------------------------

#[derive(serde::Serialize, serde::Deserialize, Default)]
struct HealthState {
    hotspot: Option<HotspotState>,
    antipat: Option<AntipatState>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct HotspotState {
    at: String,
    /// path → score, the last top set; NEW = entering this set.
    files: HashMap<String, f64>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct AntipatState {
    at: String,
    fingerprints: BTreeSet<String>,
}

fn state_path(root: &Path) -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let canon = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let key = format!("{:016x}", fnv1a64(&canon.to_string_lossy()));
    Some(
        PathBuf::from(home)
            .join(".cache")
            .join("repo")
            .join("codehealth")
            .join(format!("{key}.json")),
    )
}

fn load_state(root: &Path) -> HealthState {
    state_path(root)
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_state(root: &Path, st: &HealthState) {
    let Some(p) = state_path(root) else { return };
    if let Some(dir) = p.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(json) = serde_json::to_string(st) {
        // Write-then-rename: concurrent scans (e.g. parallel lint runs)
        // must never leave a truncated state file behind.
        let tmp = p.with_extension("tmp");
        if std::fs::write(&tmp, json).is_ok() {
            let _ = std::fs::rename(&tmp, &p);
        }
    }
}

// ---------------------------------------------------------------------------
// hotspot — churn × complexity
// ---------------------------------------------------------------------------

/// Files that changed often AND carry high branch density are where design
/// debt concentrates. Score = churn × branch-keyword count.
fn hotspot(root: &Path) -> (String, bool, String) {
    // Not a git repo is loud; a git repo without commits is just "no churn"
    // (the python twin's semantics — fresh projects must not fail lint).
    let probe = std::process::Command::new("git")
        .args(["rev-parse", "--git-dir"])
        .current_dir(root)
        .output();
    match probe {
        Ok(o) if o.status.success() => {}
        Ok(o) => {
            let reason = String::from_utf8_lossy(&o.stderr);
            return (
                String::new(),
                false,
                format!("not a git repo: {}", reason.trim()),
            );
        }
        Err(e) => return (String::new(), false, format!("git unavailable: {e}")),
    }
    let log = match std::process::Command::new("git")
        .args(["log", "--since=90.days", "--numstat", "--pretty=format:@%H"])
        .current_dir(root)
        .output()
    {
        Ok(o) => String::from_utf8_lossy(&o.stdout).into_owned(),
        Err(e) => return (String::new(), false, format!("git unavailable: {e}")),
    };

    let mut churn: HashMap<String, u64> = HashMap::new();
    let mut commits: HashMap<String, u64> = HashMap::new();
    let mut seen: HashSet<String> = HashSet::new();
    for line in log.lines() {
        if let Some(_hash) = line.strip_prefix('@') {
            seen.clear();
            continue;
        }
        let parts: Vec<&str> = line.split('\t').collect();
        if parts.len() != 3 || parts[2].is_empty() {
            continue;
        }
        let path = parts[2];
        if ignore("hotspot").is_match(path) || !seen.insert(path.to_string()) {
            continue;
        }
        let (add, del) = (
            parts[0].parse::<u64>().unwrap_or(0),
            parts[1].parse::<u64>().unwrap_or(0),
        );
        *churn.entry(path.to_string()).or_default() += add + del;
        *commits.entry(path.to_string()).or_default() += 1;
    }

    let mut rows: Vec<(String, u64, u64, u64, f64)> = Vec::new(); // path, churn, cx, commits, score
    for (path, ch) in churn {
        let Some((_, pattern)) = BRANCH.iter().find(|(e, _)| path.ends_with(e)) else {
            continue;
        };
        let Ok(text) = std::fs::read_to_string(root.join(&path)) else {
            continue;
        };
        let cx = rx(pattern).find_iter(&text).count() as u64;
        if cx == 0 {
            continue;
        }
        let score = (ch * cx) as f64 / 1000.0;
        let commits = commits[&path];
        rows.push((path, ch, cx, commits, (score * 10.0).round() / 10.0));
    }
    rows.sort_by(|a, b| b.4.total_cmp(&a.4));
    rows.truncate(15);

    let mut st = load_state(root);
    let prev: HashSet<String> = st
        .hotspot
        .as_ref()
        .map_or_default(|h| h.files.keys().cloned().collect());

    let mut out = String::new();
    let news: Vec<&(String, u64, u64, u64, f64)> =
        rows.iter().filter(|(p, ..)| !prev.contains(p)).collect();
    for (p, ..) in &news {
        out.push_str(&format!("NEW HOTSPOT {p}\n"));
    }
    // Always print the current top set, not just newly-entering files: a
    // repeat scan must re-show the backlog, not go silent once cached.
    if !rows.is_empty() {
        out.push_str(&format!(
            "{:>8} {:>7} {:>6} {:>7}  file\n",
            "score", "churn", "cx", "commits"
        ));
        for (p, ch, cx, cm, sc) in &rows {
            out.push_str(&format!("{sc:>8} {ch:>7} {cx:>6} {cm:>7}  {p}\n"));
        }
    }
    if rows.is_empty() {
        out.push_str(&format!(
            "hotspot: no measurable code churn in {} since 90.days\n",
            root.display()
        ));
    }

    st.hotspot = Some(HotspotState {
        at: crate::observe::now_iso(),
        files: rows.iter().map(|(p, .., s)| (p.clone(), *s)).collect(),
    });
    save_state(root, &st);
    (out, true, String::new())
}

// ---------------------------------------------------------------------------
// antipat — pattern packs, all current findings
// ---------------------------------------------------------------------------

/// One matching source line.
#[derive(serde::Serialize)]
pub struct AntipatHit {
    pub file: String,
    pub line: usize,
    pub text: String,
}

/// All hits for one (lang, rule, severity) triple.
#[derive(serde::Serialize)]
pub struct AntipatFinding {
    pub lang: String,
    pub rule: String,
    pub severity: String,
    pub hits: Vec<AntipatHit>,
}

/// Identity of one hit across runs: rule + file + line text (trimmed,
/// capped), NOT the line number — inserting a blank line at the top of
/// a file must not reclassify every finding below it as new.
fn fingerprint(lang: &str, rule: &str, file: &str, text: &str) -> String {
    let text: String = text.trim().chars().take(200).collect();
    format!("{lang}:{rule}:{file}:{text}")
}

/// 1-indexed lines inside a Rust `#[cfg(test)] mod ... { ... }` block.
///
/// Inline test modules are tests, not production source: antipat's
/// directory walk already prunes `tests/` trees, and these line ranges
/// give inline modules the same treatment. Brace counting is a line
/// heuristic (braces inside string literals and `//` comments are
/// ignored); an unterminated block skips to EOF, which only happens in
/// invalid Rust.
fn cfg_test_lines(text: &str) -> HashSet<usize> {
    let mut skipped = HashSet::new();
    let mut depth: Option<i32> = None;
    let mut pending_cfg = false;
    for (i, line) in text.lines().enumerate() {
        let lineno = i + 1;
        if let Some(d) = depth {
            skipped.insert(lineno);
            depth = Some(d + brace_delta(line));
            if depth == Some(0) {
                depth = None;
            }
            continue;
        }
        if pending_cfg {
            let t = line.trim_start();
            if t.starts_with("mod ") && t.contains('{') {
                let d = brace_delta(line);
                if d > 0 {
                    skipped.insert(lineno);
                    depth = Some(d);
                    pending_cfg = false;
                    continue;
                }
            } else if !(t.is_empty() || t.starts_with("#[")) {
                pending_cfg = false;
            }
        }
        if line.contains("#[cfg(test)]") {
            pending_cfg = true;
        }
    }
    skipped
}

/// Net `{` minus `}` on a line, ignoring string literals and `//`
/// comments (the two places braces routinely appear as text).
fn brace_delta(line: &str) -> i32 {
    let mut delta = 0i32;
    let mut in_string = false;
    let mut escaped = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if in_string {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_string = false;
            }
            continue;
        }
        match c {
            '"' => in_string = true,
            '/' if chars.peek() == Some(&'/') => break,
            '{' => delta += 1,
            '}' => delta -= 1,
            _ => {}
        }
    }
    delta
}

/// Scan a tree and return (findings, all fingerprints). `lang_filter` keeps
/// only one language when set (the retired Python tool's --lang flag).
fn scan_antipat(root: &Path, lang_filter: Option<&str>) -> (Vec<AntipatFinding>, BTreeSet<String>) {
    // Same walker discipline as search/symbol discovery: ignore rules,
    // hidden entries, and the size cap apply; test trees are pruned here.
    let mut files = Vec::new();
    let mut builder = ignore::WalkBuilder::new(root);
    builder
        .hidden(true)
        .require_git(false)
        .filter_entry(|entry| {
            if !entry.file_type().is_some_and(|t| t.is_dir()) {
                return true;
            }
            let name = entry.file_name().to_string_lossy();
            !ANTIPAT_PRUNE_DIRS.contains(&name.as_ref())
        });
    for entry in builder.build().flatten() {
        let Ok(meta) = entry.metadata() else { continue };
        if meta.is_file() && meta.len() <= MAX_SCAN_BYTES {
            files.push(entry.into_path());
        }
    }
    files.sort();

    // Key by (lang, rule) so each rule yields one finding with all its hits.
    let mut grouped: indexmap::IndexMap<(String, String), (String, Vec<AntipatHit>)> =
        indexmap::IndexMap::new();
    let mut all_fps = BTreeSet::new();
    for p in &files {
        let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("");
        let Some((_, lang)) = EXT_LANG
            .iter()
            .find(|(e, _)| ext == e.trim_start_matches('.'))
        else {
            continue;
        };
        if lang_filter.is_some_and(|l| !l.eq_ignore_ascii_case(lang)) {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(p) else {
            continue;
        };
        let rel = p
            .strip_prefix(root)
            .unwrap_or(p)
            .to_string_lossy()
            .into_owned();
        let skip_lines = cfg_test_lines(&text);
        for (l, rule, sev, pattern) in PACKS.iter().filter(|(lg, ..)| lg == lang) {
            for (i, line) in text.lines().enumerate() {
                if skip_lines.contains(&(i + 1)) {
                    continue;
                }
                if rx(pattern).is_match(line) {
                    // Create the group only on a hit: a rule with zero hits
                    // is not a finding and must not appear in output/JSON.
                    let (_sev, hits) = grouped
                        .entry((l.to_string(), rule.to_string()))
                        .or_insert_with(|| (sev.to_string(), Vec::new()));
                    all_fps.insert(fingerprint(l, rule, &rel, line));
                    hits.push(AntipatHit {
                        file: rel.clone(),
                        line: i + 1,
                        text: line.trim().chars().take(200).collect(),
                    });
                }
            }
        }
    }
    let findings = grouped
        .into_iter()
        .map(|((lang, rule), (severity, hits))| AntipatFinding {
            lang,
            rule,
            severity,
            hits,
        })
        .collect();
    (findings, all_fps)
}

/// Render findings as text or JSON. `prev` holds fingerprints from the last
/// run; it only feeds the honest "N new / M total" count — it never hides a
/// finding. A repeat scan re-shows the whole backlog.
fn render_antipat(
    findings: &[AntipatFinding],
    prev: &HashSet<String>,
    root: &Path,
    top: usize,
    json: bool,
) -> String {
    let total: usize = findings.iter().map(|f| f.hits.len()).sum();
    if json {
        return serde_json::to_string_pretty(findings).unwrap_or_else(|e| format!("\"{e}\""));
    }
    let mut out = String::new();
    let mut new_total = 0usize;
    for f in findings {
        new_total += f
            .hits
            .iter()
            .filter(|h| !prev.contains(&fingerprint(&f.lang, &f.rule, &h.file, &h.text)))
            .count();
        out.push_str(&format!("{}/{}: {}\n", f.lang, f.rule, f.hits.len()));
        for h in f.hits.iter().take(top) {
            let shown: String = h.text.chars().take(120).collect();
            out.push_str(&format!("  {}:{}  {}\n", h.file, h.line, shown));
        }
    }
    if total == 0 {
        out.push_str(&format!("antipat: no findings in {}\n", root.display()));
    } else {
        out.push_str(&format!("{new_total} new / {total} total findings\n"));
    }
    out
}

/// Persist the run's fingerprints for external tooling. Never used to
/// suppress output.
fn record_antipat_state(root: &Path, all_fps: BTreeSet<String>) {
    let mut st = load_state(root);
    st.antipat = Some(AntipatState {
        at: crate::observe::now_iso(),
        fingerprints: all_fps,
    });
    save_state(root, &st);
}

fn antipat(root: &Path) -> (String, bool, String) {
    let prev: HashSet<String> = load_state(root)
        .antipat
        .as_ref()
        .map_or_default(|a| a.fingerprints.iter().cloned().collect());
    let (findings, all_fps) = scan_antipat(root, None);
    let out = render_antipat(&findings, &prev, root, 3, false);
    record_antipat_state(root, all_fps);
    (out, true, String::new())
}

/// Standalone `repo antipat` entry point (merged from the retired
/// `~/bin/antipat` Python tool). Prints to stdout, returns the process exit
/// code: 1 with --fail when any finding exists, else 0.
pub fn antipat_run(root: &Path, lang: Option<&str>, top: usize, json: bool, fail: bool) -> i32 {
    let root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let prev: HashSet<String> = load_state(&root)
        .antipat
        .as_ref()
        .map_or_default(|a| a.fingerprints.iter().cloned().collect());
    let (findings, all_fps) = scan_antipat(&root, lang);
    let total: usize = findings.iter().map(|f| f.hits.len()).sum();
    let out = render_antipat(&findings, &prev, &root, top, json);
    print!("{out}");
    record_antipat_state(&root, all_fps);
    i32::from(fail && total > 0)
}

// ---------------------------------------------------------------------------
// lint wiring
// ---------------------------------------------------------------------------

/// The two report-bearing universal checks, executed. Never fails the lint —
/// only a missing git or a non-git directory makes Hotspot loud
/// (success=false), matching the python engines' error semantics.
pub fn checks(root: &Path) -> Vec<RunResult> {
    let root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    type CheckFn = fn(&Path) -> (String, bool, String);
    [
        ("Hotspot", hotspot as CheckFn),
        ("Antipat", antipat as CheckFn),
    ]
    .into_iter()
    .map(|(name, f)| {
        let start = Instant::now();
        let (stdout, ok, err) = f(&root);
        RunResult {
            name: name.to_string(),
            success: ok,
            exit_code: i32::from(!ok),
            stdout,
            stderr: err,
            cmd: vec!["builtin".into(), name.to_lowercase()],
            duration_ms: start.elapsed().as_millis(),
            report: true,
        }
    })
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn branch_regexes_count_matches() {
        assert_eq!(
            rx(BRANCH[0].1).find_iter("if a && b { match x }").count(),
            3
        );
        assert_eq!(rx(BRANCH[0].1).find_iter("Option<String>").count(), 0);
    }

    #[test]
    fn pack_regexes_fire() {
        assert!(rx(r"\.unwrap\(\)").is_match("x.unwrap();"));
        assert!(!rx(r"\.unwrap\(\)").is_match("x.expect(1);"));
        assert!(rx(r"\blet _ =").is_match("let _ = foo();"));
        assert!(rx(r"^\s*_\s*=\s*\w+\.(Do|Exec|Query|Close)\(").is_match("  _ = tx.Close("));
        assert!(!rx(r"^\s*_\s*=\s*\w+\.(Do|Exec|Query|Close)\(").is_match("x = tx.Close("));
    }

    #[test]
    fn fingerprints_survive_line_shifts() {
        // Inserting lines above a hit moves its line number; the hit is
        // the same finding, not a new one. Fingerprints key on line
        // text for exactly this reason.
        let dir = std::env::temp_dir().join(format!("repo-antipat-shift-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.rs"), "fn a() { x.unwrap(); }\n").unwrap();
        let (_, first) = scan_antipat(&dir, None);
        std::fs::write(dir.join("a.rs"), "\n\n\nfn a() { x.unwrap(); }\n").unwrap();
        let (findings, _) = scan_antipat(&dir, None);
        let prev: HashSet<String> = first.into_iter().collect();
        let out = render_antipat(&findings, &prev, &dir, 3, false);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(
            out.contains("0 new / 1 total"),
            "shifted hit must not count as new: {out}"
        );
    }

    #[test]
    fn scan_respects_gitignore() {
        // Generated, gitignored sources must not flood antipat: the scan
        // follows the same ignore rules as the search/symbol walkers.
        let dir =
            std::env::temp_dir().join(format!("repo-antipat-gitignore-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(".gitignore"), "generated.rs\n").unwrap();
        std::fs::write(dir.join("generated.rs"), "fn g() { x.unwrap(); }\n").unwrap();
        std::fs::write(dir.join("a.rs"), "fn real() { y.unwrap(); }\n").unwrap();
        let (findings, _) = scan_antipat(&dir, None);
        let _ = std::fs::remove_dir_all(&dir);
        let files: Vec<&str> = findings
            .iter()
            .flat_map(|f| f.hits.iter().map(|h| h.file.as_str()))
            .collect();
        assert!(
            files.iter().all(|f| *f == "a.rs"),
            "gitignored file must not be scanned: {files:?}"
        );
        assert!(!files.is_empty(), "tracked file must still be scanned");
    }

    #[test]
    fn ignore_rules_prune() {
        assert!(ignore("hotspot").is_match("target/debug/x.rs"));
        assert!(ignore("hotspot").is_match("Cargo.lock"));
        assert!(!ignore("hotspot").is_match("src/main.rs"));
        // Hotspot counts test files (churn truth); antipat excludes test
        // trees in its walker filter instead (ANTIPAT_PRUNE_DIRS).
        assert!(!ignore("hotspot").is_match("tests/registry.rs"));
    }

    #[test]
    fn scan_omits_rules_with_no_hits() {
        // A rule with zero hits is not a finding: scanning a clean file
        // must yield no findings at all, not one empty entry per pack.
        let dir = std::env::temp_dir().join(format!("repo-antipat-clean-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.rs"), "fn ok() {}\n").unwrap();
        let (findings, _) = scan_antipat(&dir, None);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(
            findings.is_empty(),
            "clean file must produce no findings, got {} rules",
            findings.len()
        );
    }

    #[test]
    fn scan_skips_cfg_test_modules() {
        // Inline #[cfg(test)] modules are tests: their asserts/unwraps are
        // owned by the lint floor (clippy/test builds), not antipat. Code
        // after the test module is still scanned.
        let dir = std::env::temp_dir().join(format!("repo-antipat-testmod-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let src = "fn real() { let _ = x.unwrap(); }\n#[cfg(test)]\nmod tests {\n    fn t() { y.unwrap(); }\n}\nfn after() { let _ = z.unwrap(); }\n";
        std::fs::write(dir.join("a.rs"), src).unwrap();
        let (findings, _) = scan_antipat(&dir, None);
        let _ = std::fs::remove_dir_all(&dir);
        let lines: Vec<usize> = findings
            .iter()
            .flat_map(|f| f.hits.iter().map(|h| h.line))
            .collect();
        assert!(
            lines.contains(&1),
            "real code hit must be reported: {lines:?}"
        );
        assert!(
            !lines.contains(&4),
            "cfg(test) hit must be skipped: {lines:?}"
        );
        assert!(
            lines.contains(&6),
            "code after the test module must be reported: {lines:?}"
        );
    }

    #[test]
    fn checks_are_report_bearing_and_succeed_on_a_git_repo() {
        let dir = std::env::temp_dir().join(format!("repo-chk-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let ok = std::process::Command::new("git")
            .args(["init", "-q", "."])
            .current_dir(&dir)
            .status()
            .unwrap()
            .success();
        let results = checks(&dir);
        let _ = std::fs::remove_dir_all(&dir);
        if !ok {
            return; // no git on PATH — nothing to assert here
        }
        assert_eq!(results.len(), 2);
        assert!(results.iter().all(|r| r.success && r.report));
    }
}
