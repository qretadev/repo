//! Project detection + command tables — fully data-driven.
//!
//! Detection rules and command definitions live in an embedded YAML
//! (`defaults.yaml`), overridable by `~/.config/repo/repo.yaml` (global) and
//! `./repo.yaml` (local). CEL expressions power both *detection* (`detect`
//! field) and per-command *conditions* (`when` field). See the header of
//! `defaults.yaml` for the host-function reference.

use anyhow::Context as _;
use cel_interpreter::{Context, Program, Value};
use colored::Colorize;
use indexmap::IndexMap;
use regex::Regex;
use serde::Deserialize;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Clone)]
pub struct CommandDef {
    pub name: String,
    pub cmd: Vec<String>,
    when: Option<Arc<Program>>,
    pub check_cmd: Option<Vec<String>>,
    pub fix_cmd: Option<Vec<String>>,
    /// `repo test --coverage` template, when the command defines one.
    pub coverage_cmd: Option<Vec<String>>,
    /// `repo test --watch` template, when the command defines one.
    pub watch_cmd: Option<Vec<String>>,
    pub cost: u32,
    /// A security/vulnerability check (audit, govulncheck, …). Always runs even
    /// when a project-defined `lint` task takes over — security is orthogonal
    /// to whatever the project's own lint script does.
    pub security: bool,
    /// Stdout is the product (delta/finding reports) — print it even on
    /// success instead of swallowing it behind the ✓ line.
    pub report: bool,
}

impl CommandDef {
    /// Lint-style mode resolution: use `fix_cmd` when fixing, else `cmd`.
    pub fn resolve_fix(&self, fix: bool) -> &[String] {
        if fix {
            self.fix_cmd.as_ref().unwrap_or(&self.cmd)
        } else {
            &self.cmd
        }
    }
}

#[derive(Clone, Default)]
pub struct Commands {
    pub lint: Vec<CommandDef>,
    pub fmt: Vec<CommandDef>,
    pub build: Vec<CommandDef>,
    pub test: Vec<CommandDef>,
    pub run: Vec<CommandDef>,
}

impl Commands {
    pub fn get(&self, kind: Kind) -> &[CommandDef] {
        match kind {
            Kind::Lint => &self.lint,
            Kind::Fmt => &self.fmt,
            Kind::Build => &self.build,
            Kind::Test => &self.test,
            Kind::Run => &self.run,
        }
    }

    fn all_cmds(&self) -> impl Iterator<Item = &CommandDef> {
        self.lint
            .iter()
            .chain(self.fmt.iter())
            .chain(self.build.iter())
            .chain(self.test.iter())
            .chain(self.run.iter())
    }
}

pub struct ProjectType {
    pub id: String,
    pub name: String,
    detect: Arc<Program>,
    pub commands: Commands,
    pub context: Option<ContextDef>,
}

/// Compiled per-language intelligence rules (from the YAML `context:` block).
pub struct ContextDef {
    stack: Option<String>,
    runtime: Option<String>,
    cli: Option<Arc<Program>>,
    library: Option<Arc<Program>>,
    gates: Vec<(String, Option<Arc<Program>>)>,
    entries: Vec<(String, String, Option<Arc<Program>>)>,
}

/// One project's evaluated intelligence, ready to format.
#[derive(Clone)]
pub struct Intelligence {
    pub stack: String,
    pub runtime: String,
    pub arch: String,
    pub gates: Vec<String>,
    pub entry: Option<(String, String)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Lint,
    Fmt,
    Build,
    Test,
    Run,
}

// ============ detector ============

pub struct Detector {
    root: PathBuf,
    projects: Vec<ProjectType>,
    universal: Commands,
    cel: Context<'static>,
    task_runners: Arc<crate::tasks::TaskRunners>,
}

impl Detector {
    pub fn new(cwd: PathBuf) -> anyhow::Result<Self> {
        // The root is carried explicitly and every file read joins it:
        // no process-global cwd mutation, so Detector construction is
        // safe from any thread and relative CLI paths keep meaning
        // "relative to where the user invoked repo".
        let root = find_root(&cwd);
        let pkg = read_json(&root.join("package.json"));
        let pm = detect_package_manager(&root).unwrap_or("npm");
        let task_runners = Arc::new(crate::tasks::TaskRunners::discover(&root, &pkg, pm));
        let cfg = load_config(&root)?;
        let mut cel = cel_context(&pkg, &root);

        // Phase 2 — compile detect exprs, build projects, evaluate detection.
        let mut projects = Vec::with_capacity(cfg.projects.len());
        let mut detected = HashSet::new();
        for (id, p) in &cfg.projects {
            let detect = Arc::new(compile_cel(&p.detect, id)?);
            validate_bool(&detect, &cel, id)?;
            if eval_bool(&detect, &cel) {
                detected.insert(id.clone());
            }
            let commands = build_commands(p, pm)?;
            let context = build_context(&p.context)?;
            projects.push(ProjectType {
                name: p.name.clone().unwrap_or_else(|| id.clone()),
                id: id.clone(),
                detect,
                commands,
                context,
            });
        }

        // Phase 3 — expose detection results to command `when` expressions.
        let det = Arc::new(detected);
        cel.add_function("project", move |id: Arc<String>| -> bool {
            det.contains(id.as_str())
        });

        // Expose `task(name)` — true if any task runner (mise/npm/deno/just/
        // make, and lazily gradle) defines a task named `name`. Used by
        // `run`/`lint`/`fmt` fallback + preference logic and available to YAML
        // `when` expressions.
        let tr = Arc::clone(&task_runners);
        cel.add_function("task", move |name: Arc<String>| -> bool {
            tr.has(name.as_str())
        });

        // Phase 4 — validate every `when` expression (project() now available).
        for p in &projects {
            for c in p.commands.all_cmds() {
                if let Some(w) = &c.when {
                    validate_bool(w, &cel, &format!("{}.{}", p.id, c.name))?;
                }
            }
        }

        // Phase 5 — build + validate universal commands.
        let universal = Commands {
            lint: build_cmds(&cfg.lint, pm)?,
            fmt: build_cmds(&cfg.fmt, pm)?,
            build: build_cmds(&cfg.build, pm)?,
            test: build_cmds(&cfg.test, pm)?,
            run: build_cmds(&cfg.run, pm)?,
        };
        for c in universal.all_cmds() {
            if let Some(w) = &c.when {
                validate_bool(w, &cel, &format!("universal.{}", c.name))?;
            }
        }

        Ok(Self {
            root,
            projects,
            universal,
            cel,
            task_runners,
        })
    }

    /// Repository root every relative path in this detector resolves
    /// against (nearest `.git` ancestor of the invocation directory,
    /// else the invocation directory itself).
    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn detect_project_types(&self) -> Vec<&ProjectType> {
        self.projects
            .iter()
            .filter(|p| eval_bool(&p.detect, &self.cel))
            .collect()
    }

    /// Evaluate the `context:` intelligence block for every detected project
    /// that declares one. Aggregation (stack join, gate union, …) is left to
    /// the caller — this returns raw per-project results.
    pub fn intelligence(&self) -> Vec<Intelligence> {
        self.detect_project_types()
            .iter()
            .filter_map(|p| p.context.as_ref().map(|c| eval_intel(c, &self.cel)))
            .collect()
    }

    pub fn universal_commands(&self) -> &Commands {
        &self.universal
    }

    /// The discovered task runners (mise/npm/deno/just/make/gradle).
    pub fn task_runners(&self) -> &crate::tasks::TaskRunners {
        &self.task_runners
    }

    /// Synthesize a `CommandDef` for the first runner defining `name`
    /// (priority `mise → just → make → deno → npm → gradle`), else `None`.
    pub fn runner_cmd(&self, name: &str) -> Option<CommandDef> {
        let found = self.task_runners.find(name)?;
        Some(CommandDef {
            name: found.display(),
            cmd: found.argv,
            when: None,
            check_cmd: None,
            fix_cmd: None,
            coverage_cmd: None,
            watch_cmd: None,
            cost: 0,
            security: false,
            report: false,
        })
    }

    /// Print every runner that defines any of `names`, for `--list` display.
    pub fn list_runners(&self, names: &[&str]) {
        let mut rows: Vec<(String, String)> = Vec::new();
        for name in names {
            for f in self.task_runners.list(name) {
                rows.push((f.runner.label().to_string(), f.display()));
            }
        }
        if rows.is_empty() {
            return;
        }
        println!();
        println!("{}", "Task runners:".blue());
        for (runner, argv) in rows {
            println!("  - [{runner}] {argv}");
        }
    }

    pub fn get_applicable(&self, cmds: &[CommandDef]) -> Vec<CommandDef> {
        cmds.iter()
            .filter(|c| c.when.as_ref().is_none_or(|w| eval_bool(w, &self.cel)))
            .cloned()
            .collect()
    }

    pub fn get_commands_by_type(&self, kind: Kind) -> Vec<CommandDef> {
        let detected = self.detect_project_types();
        let mut out: Vec<CommandDef> = self.get_applicable(self.universal.get(kind));
        let multi = detected.len() > 1;
        for project in &detected {
            for mut cmd in self.get_applicable(project.commands.get(kind)) {
                if multi {
                    cmd.name = format!("{}: {}", project.name, cmd.name);
                }
                out.push(cmd);
            }
        }
        out
    }

    pub fn list_commands(&self, kind: Kind, label: &str, include_universal: bool) {
        let detected = self.detect_project_types();
        let universal = if include_universal {
            self.get_applicable(self.universal.get(kind))
        } else {
            vec![]
        };

        println!("{}", format!("Detected {label}:").blue());

        if detected.is_empty() && universal.is_empty() {
            println!("{}", format!("  No {label} found").yellow());
            return;
        }

        if !universal.is_empty() {
            println!();
            println!("{}", "Universal:".blue());
            for c in &universal {
                println!("  - {}: {}", c.name, c.cmd.join(" "));
            }
        }

        for project in &detected {
            let commands = self.get_applicable(project.commands.get(kind));
            if commands.is_empty() {
                continue;
            }
            println!();
            println!("  {}:", project.name.green());
            for c in &commands {
                println!("    - {}: {}", c.name, c.cmd.join(" "));
            }
        }
    }
}

/// Resolve the command array for a given mode (mirrors getCommandForMode).
pub fn command_for_mode(cmd: &CommandDef, check_mode: bool) -> &[String] {
    if check_mode {
        if let Some(c) = cmd.check_cmd.as_ref() {
            return c;
        }
    } else if let Some(c) = cmd.fix_cmd.as_ref() {
        return c;
    }
    &cmd.cmd
}

// ---- project root + file helpers ----

/// Walk up from `start` to the nearest directory containing `.git`.
/// Falls back to `start` itself if none found (non-Git projects).
/// Compile a constant regex pattern. Callers pass compile-time string
/// literals only; a panic here means a pattern in this codebase is
/// invalid, which the tests exercising each parser catch. Centralising
/// the expect keeps proven-static patterns out of the unwrap noise
/// antipat reports on user code.
pub(crate) fn static_regex(pattern: &str) -> Regex {
    Regex::new(pattern).expect("static regex pattern must compile")
}

pub(crate) fn find_root(start: &Path) -> PathBuf {
    for dir in start.ancestors() {
        if dir.join(".git").exists() {
            return dir.to_path_buf();
        }
    }
    start.to_path_buf()
}

fn read_json(path: &Path) -> Option<serde_json::Value> {
    fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
}

fn detect_package_manager(root: &Path) -> Option<&'static str> {
    if root.join("pnpm-lock.yaml").exists() {
        Some("pnpm")
    } else if root.join("yarn.lock").exists() {
        Some("yarn")
    } else if root.join("bun.lockb").exists() {
        Some("bun")
    } else if root.join("package-lock.json").exists() {
        Some("npm")
    } else {
        None
    }
}

pub(crate) const DEFAULTS: &str = include_str!("defaults.yaml");

#[derive(Deserialize, Default)]
struct RepoConfig {
    #[serde(default)]
    projects: IndexMap<String, ProjectRaw>,
    #[serde(default)]
    lint: Vec<CommandRaw>,
    #[serde(default)]
    fmt: Vec<CommandRaw>,
    #[serde(default)]
    build: Vec<CommandRaw>,
    #[serde(default)]
    test: Vec<CommandRaw>,
    #[serde(default)]
    run: Vec<CommandRaw>,
}

#[derive(Deserialize)]
struct ProjectRaw {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    detect: String,
    #[serde(default)]
    lint: Vec<CommandRaw>,
    #[serde(default)]
    fmt: Vec<CommandRaw>,
    #[serde(default)]
    build: Vec<CommandRaw>,
    #[serde(default)]
    test: Vec<CommandRaw>,
    #[serde(default)]
    run: Vec<CommandRaw>,
    #[serde(default)]
    context: Option<ContextRaw>,
}

#[derive(Deserialize)]
struct CommandRaw {
    name: String,
    cmd: String,
    #[serde(default)]
    when: Option<String>,
    #[serde(default)]
    fix: Option<String>,
    #[serde(default)]
    check: Option<String>,
    #[serde(default)]
    coverage: Option<String>,
    #[serde(default)]
    watch: Option<String>,
    #[serde(default)]
    cost: u32,
    #[serde(default)]
    security: bool,
    #[serde(default)]
    report: bool,
}

#[derive(Deserialize, Default)]
struct ContextRaw {
    #[serde(default)]
    stack: Option<String>,
    #[serde(default)]
    runtime: Option<String>,
    #[serde(default)]
    arch: Option<ArchRaw>,
    #[serde(default)]
    gates: Vec<GateRaw>,
    #[serde(default)]
    entry_points: Vec<EntryRaw>,
}

#[derive(Deserialize, Default)]
struct ArchRaw {
    #[serde(default)]
    cli: Option<String>,
    #[serde(default)]
    library: Option<String>,
}

#[derive(Deserialize)]
struct GateRaw {
    name: String,
    #[serde(default)]
    when: Option<String>,
}

#[derive(Deserialize)]
struct EntryRaw {
    path: String,
    purpose: String,
    #[serde(default)]
    when: Option<String>,
}

fn load_config(root: &Path) -> anyhow::Result<RepoConfig> {
    let mut configs = Vec::new();

    configs.push(parse_yaml(DEFAULTS, "embedded defaults")?);

    if let Some(dir) = global_config_dir() {
        let path = dir.join("repo.yaml");
        if let Ok(content) = fs::read_to_string(&path) {
            configs.push(parse_yaml(&content, &path.display().to_string())?);
        }
    }

    if let Ok(content) = fs::read_to_string(root.join("repo.yaml")) {
        configs.push(parse_yaml(&content, "repo.yaml")?);
    }

    Ok(configs.into_iter().reduce(merge_pair).unwrap_or_default())
}

fn parse_yaml(content: &str, source: &str) -> anyhow::Result<RepoConfig> {
    serde_yaml::from_str(content).with_context(|| format!("failed to parse {source}"))
}

fn global_config_dir() -> Option<PathBuf> {
    std::env::var("XDG_CONFIG_HOME")
        .ok()
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var("HOME")
                .ok()
                .map(|h| PathBuf::from(h).join(".config"))
        })
        .map(|p| p.join("repo"))
}

/// Deep-merge `over` into `base`. Projects merge by id; command lists
/// merge by name (replace existing, append new).
fn merge_pair(mut base: RepoConfig, over: RepoConfig) -> RepoConfig {
    for (id, p) in over.projects {
        if let Some(b) = base.projects.get_mut(&id) {
            if !p.detect.is_empty() {
                b.detect = p.detect;
            }
            if p.name.is_some() {
                b.name = p.name;
            }
            merge_cmds(&mut b.lint, p.lint);
            merge_cmds(&mut b.fmt, p.fmt);
            merge_cmds(&mut b.build, p.build);
            merge_cmds(&mut b.test, p.test);
            merge_cmds(&mut b.run, p.run);
        } else {
            base.projects.insert(id, p);
        }
    }
    merge_cmds(&mut base.lint, over.lint);
    merge_cmds(&mut base.fmt, over.fmt);
    merge_cmds(&mut base.build, over.build);
    merge_cmds(&mut base.test, over.test);
    merge_cmds(&mut base.run, over.run);
    base
}

fn merge_cmds(base: &mut Vec<CommandRaw>, over: Vec<CommandRaw>) {
    for cmd in over {
        if let Some(i) = base.iter().position(|c| c.name == cmd.name) {
            base[i] = cmd;
        } else {
            base.push(cmd);
        }
    }
}

// ============ command building ============

fn build_commands(p: &ProjectRaw, pm: &str) -> anyhow::Result<Commands> {
    Ok(Commands {
        lint: build_cmds(&p.lint, pm)?,
        fmt: build_cmds(&p.fmt, pm)?,
        build: build_cmds(&p.build, pm)?,
        test: build_cmds(&p.test, pm)?,
        run: build_cmds(&p.run, pm)?,
    })
}

/// Compile a project's `context:` intelligence block into runnable programs.
fn build_context(raw: &Option<ContextRaw>) -> anyhow::Result<Option<ContextDef>> {
    let Some(r) = raw.as_ref() else {
        return Ok(None);
    };
    // `=`-prefixed stack/runtime strings are CEL programs evaluated
    // lazily by cel_or_literal; compile-check them at startup so a
    // syntax error fails Detector construction, not a later context run.
    for (label, value) in [("context.stack", &r.stack), ("context.runtime", &r.runtime)] {
        if let Some(expr) = value.as_deref().and_then(|s| s.strip_prefix('=')) {
            compile_cel(expr, label)?;
        }
    }
    let (cli, library) = match &r.arch {
        Some(a) => (
            a.cli
                .as_ref()
                .map(|e| compile_cel(e, "context.arch.cli"))
                .transpose()?
                .map(Arc::new),
            a.library
                .as_ref()
                .map(|e| compile_cel(e, "context.arch.library"))
                .transpose()?
                .map(Arc::new),
        ),
        None => (None, None),
    };
    let mut gates = Vec::with_capacity(r.gates.len());
    for g in &r.gates {
        let when = g
            .when
            .as_ref()
            .map(|e| compile_cel(e, &format!("context.gates.{}", g.name)))
            .transpose()?
            .map(Arc::new);
        gates.push((g.name.clone(), when));
    }
    let mut entries = Vec::with_capacity(r.entry_points.len());
    for e in &r.entry_points {
        let when = e
            .when
            .as_ref()
            .map(|w| compile_cel(w, "context.entry_points"))
            .transpose()?
            .map(Arc::new);
        entries.push((e.path.clone(), e.purpose.clone(), when));
    }
    Ok(Some(ContextDef {
        stack: r.stack.clone(),
        runtime: r.runtime.clone(),
        cli,
        library,
        gates,
        entries,
    }))
}

fn build_cmds(raws: &[CommandRaw], pm: &str) -> anyhow::Result<Vec<CommandDef>> {
    raws.iter().map(|r| build_cmd(r, pm)).collect()
}

fn build_cmd(raw: &CommandRaw, pm: &str) -> anyhow::Result<CommandDef> {
    Ok(CommandDef {
        name: raw.name.clone(),
        cmd: sub_pm(&raw.cmd, pm)?,
        when: raw
            .when
            .as_ref()
            .map(|s| compile_cel(s, &raw.name).map(Arc::new))
            .transpose()?,
        fix_cmd: raw.fix.as_ref().map(|s| sub_pm(s, pm)).transpose()?,
        check_cmd: raw.check.as_ref().map(|s| sub_pm(s, pm)).transpose()?,
        coverage_cmd: raw.coverage.as_ref().map(|s| sub_pm(s, pm)).transpose()?,
        watch_cmd: raw.watch.as_ref().map(|s| sub_pm(s, pm)).transpose()?,
        cost: raw.cost,
        security: raw.security,
        report: raw.report,
    })
}

/// Replace `{pm}` then split into argv with shell-word rules (single /
/// double quotes and backslash escapes), so a configured command can
/// pass one argument containing spaces: `run "hello world"`.
fn sub_pm(s: &str, pm: &str) -> anyhow::Result<Vec<String>> {
    let substituted = s.replace("{pm}", pm);
    split_shell_words(&substituted).with_context(|| format!("parsing command '{s}'"))
}

fn split_shell_words(s: &str) -> anyhow::Result<Vec<String>> {
    let mut out: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut in_token = false;
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                in_token = true;
                let mut closed = false;
                for n in chars.by_ref() {
                    if n == '\'' {
                        closed = true;
                        break;
                    }
                    cur.push(n);
                }
                if !closed {
                    anyhow::bail!("unterminated single quote");
                }
            }
            '"' => {
                in_token = true;
                let mut closed = false;
                while let Some(n) = chars.next() {
                    match n {
                        '"' => {
                            closed = true;
                            break;
                        }
                        '\\' => {
                            if let Some(e) = chars.next() {
                                cur.push(e);
                            }
                        }
                        _ => cur.push(n),
                    }
                }
                if !closed {
                    anyhow::bail!("unterminated double quote");
                }
            }
            '\\' => {
                in_token = true;
                if let Some(n) = chars.next() {
                    cur.push(n);
                } else {
                    cur.push('\\');
                }
            }
            c if c.is_whitespace() => {
                if in_token {
                    out.push(std::mem::take(&mut cur));
                    in_token = false;
                }
            }
            _ => {
                in_token = true;
                cur.push(c);
            }
        }
    }
    if in_token {
        out.push(cur);
    }
    Ok(out)
}

// ============ CEL helpers ============

fn compile_cel(expr: &str, label: &str) -> anyhow::Result<Program> {
    Program::compile(expr).map_err(|e| anyhow::anyhow!("CEL error in '{label}': {e}"))
}

fn eval_bool(prog: &Program, ctx: &Context) -> bool {
    // Startup validation (validate_bool) already rejects expressions
    // that don't evaluate to bool once; a failure here means the state
    // changed under a live Detector. Surface it rather than silently
    // treating the condition as false.
    match prog.execute(ctx) {
        Ok(Value::Bool(b)) => b,
        Ok(v) => {
            eprintln!(
                "warning: CEL expression must evaluate to bool, got {v:?}; treating as false"
            );
            false
        }
        Err(e) => {
            eprintln!("warning: CEL evaluation failed ({e}); treating as false");
            false
        }
    }
}

/// Evaluate one project's compiled intelligence block against the CEL context.
fn eval_intel(ctx: &ContextDef, cel: &Context) -> Intelligence {
    let stack = ctx
        .stack
        .as_ref()
        .map_or_default(|s| cel_or_literal(s, cel));
    let runtime = ctx
        .runtime
        .as_ref()
        .map_or_default(|r| cel_or_literal(r, cel));
    let arch = if ctx.cli.as_ref().is_some_and(|p| eval_bool(p, cel)) {
        "CLI"
    } else if ctx.library.as_ref().is_some_and(|p| eval_bool(p, cel)) {
        "Library"
    } else {
        "CLI"
    }
    .to_string();
    let gates = ctx
        .gates
        .iter()
        .filter(|(_, w)| w.as_ref().is_none_or(|p| eval_bool(p, cel)))
        .map(|(n, _)| n.clone())
        .collect();
    let entry = ctx.entries.iter().find_map(|(path, purpose, when)| {
        let matched = match when {
            Some(p) => eval_bool(p, cel),
            None => Path::new(path).exists(),
        };
        matched.then(|| (path.clone(), purpose.clone()))
    });
    Intelligence {
        stack,
        runtime,
        arch,
        gates,
        entry,
    }
}

/// A `=`-prefixed string is a CEL expression returning a String; otherwise the
/// string is a literal. Keeps `runtime: Rust` readable while allowing
/// `runtime: '="Python " + read(".python-version")'`.
fn cel_or_literal(raw: &str, cel: &Context) -> String {
    if let Some(expr) = raw.strip_prefix('=') {
        // Compile errors are rejected at build_context startup; an
        // execution failure here warns and yields empty (callers filter
        // empty stack/runtime values) instead of leaking the raw
        // "=expression" as if it were the literal value.
        match Program::compile(expr) {
            Ok(prog) => match prog.execute(cel) {
                Ok(Value::String(s)) => return s.trim().to_string(),
                Ok(v) => {
                    eprintln!("warning: CEL expression '{expr}' must evaluate to string, got {v:?}")
                }
                Err(e) => eprintln!("warning: CEL expression '{expr}' failed: {e}"),
            },
            Err(e) => eprintln!("warning: CEL expression '{expr}' does not compile: {e}"),
        }
        return String::new();
    }
    raw.to_string()
}

fn validate_bool(prog: &Program, ctx: &Context, label: &str) -> anyhow::Result<()> {
    match prog.execute(ctx) {
        Ok(Value::Bool(_)) => Ok(()),
        Ok(v) => anyhow::bail!("CEL '{label}' must evaluate to bool, got {v:?}"),
        Err(e) => anyhow::bail!("CEL '{label}': {e}"),
    }
}

/// Build a CEL evaluation context rooted at `root`: every path the host
/// functions touch resolves under the root, never the process cwd.
fn cel_context(pkg: &Option<serde_json::Value>, root: &Path) -> Context<'static> {
    let pkg = Arc::new(pkg.clone());
    let mut ctx = Context::default();

    // repo_root — available to expressions that need it, but not required.
    let _ = ctx.add_variable("repo_root", root.to_string_lossy().into_owned());

    let glob_root = root.to_path_buf();
    ctx.add_function("glob", move |pattern: Arc<String>| -> bool {
        let p = pattern.as_str();
        if !p.contains('*') && !p.contains('?') && !p.contains('[') {
            return glob_root.join(p).exists();
        }
        let full = glob_root.join(p);
        glob::glob(&full.to_string_lossy()).is_ok_and(|mut it| it.next().is_some())
    });

    let contains_root = root.to_path_buf();
    ctx.add_function(
        "contains",
        move |name: Arc<String>, needle: Arc<String>| -> bool {
            fs::read_to_string(contains_root.join(name.as_str()))
                .is_ok_and(|c| c.contains(needle.as_str()))
        },
    );

    let read_root = root.to_path_buf();
    ctx.add_function("read", move |name: Arc<String>| -> String {
        fs::read_to_string(read_root.join(name.as_str())).unwrap_or_default()
    });

    // script(name) — package.json defines a script named `name`.
    ctx.add_function("script", move |name: Arc<String>| -> bool {
        pkg.as_ref()
            .as_ref()
            .and_then(|v| v.get("scripts"))
            .and_then(|s| s.get(name.as_str()))
            .is_some()
    });

    // bin(name) — binary is on PATH.
    ctx.add_function("bin", move |name: Arc<String>| -> bool {
        which::which(name.as_str()).is_ok()
    });

    ctx
}

// ============ tests ============

#[cfg(test)]
mod tests {
    use super::*;

    fn cwd() -> PathBuf {
        std::env::current_dir().unwrap()
    }

    #[test]
    fn cel_host_functions() {
        let root = find_root(&cwd());
        let pkg = read_json(&root.join("package.json"));
        let ctx = cel_context(&pkg, &root);
        let eval = |src: &str| -> bool {
            matches!(
                Program::compile(src).unwrap().execute(&ctx),
                Ok(Value::Bool(true))
            )
        };
        assert!(eval("glob('Cargo.toml')"));
        assert!(!eval("glob('nope.xyz')"));
        assert!(eval("glob('src/**/*.rs')"));
        assert!(eval("glob('*.toml')"));
        assert!(!eval("glob('*.py')"));
        assert!(eval("contains('Cargo.toml', '[package]')"));
        assert!(!eval("contains('Cargo.toml', 'zz-not-present')"));
    }

    #[test]
    fn repo_root_available() {
        let root = find_root(&cwd());
        let ctx = cel_context(&None, &root);
        let val = Program::compile("repo_root")
            .unwrap()
            .execute(&ctx)
            .unwrap();
        let expected = root.canonicalize().unwrap_or(root);
        assert!(
            matches!(val, Value::String(ref s) if Path::new(s.as_str()) == expected),
            "repo_root should be the detected root {expected:?}, got {val:?}"
        );
    }

    #[test]
    fn find_root_from_subdir() {
        // Hermetic: the boundary is a `.git` dir this test creates, not
        // whatever enclosing repo the test runner happens to sit in
        // (packaged/archive trees have no `.git` at all).
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("repo-findroot-{nanos}"));
        std::fs::create_dir_all(root.join(".git")).unwrap();
        let subdir = root.join("src/commands");
        std::fs::create_dir_all(&subdir).unwrap();
        let found = find_root(&subdir);
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(found, root, "should walk up to .git boundary");
    }

    #[test]
    fn defaults_load_and_detect_rust() {
        let d = Detector::new(cwd()).unwrap();
        let ids: Vec<&str> = d
            .detect_project_types()
            .iter()
            .map(|p| p.id.as_str())
            .collect();
        assert!(ids.contains(&"rust"), "rust should be detected: {ids:?}");
    }

    #[test]
    fn sub_pm_splits_and_substitutes() {
        assert_eq!(
            sub_pm("cargo build", "npm").unwrap(),
            vec!["cargo", "build"]
        );
        assert_eq!(sub_pm("{pm} test", "pnpm").unwrap(), vec!["pnpm", "test"]);
        assert_eq!(
            sub_pm("{pm} run build", "yarn").unwrap(),
            vec!["yarn", "run", "build"]
        );
    }

    #[test]
    fn shell_words_keep_quoted_arguments_together() {
        assert_eq!(
            sub_pm("run \"hello world\"", "npm").unwrap(),
            vec!["run", "hello world"]
        );
        assert_eq!(
            sub_pm("echo 'a b' c\\ d", "npm").unwrap(),
            vec!["echo", "a b", "c d"]
        );
        assert_eq!(
            sub_pm("echo \\\"x\\\"", "npm").unwrap(),
            vec!["echo", "\"x\""]
        );
        assert!(
            sub_pm("echo \"open", "npm").is_err(),
            "unterminated quote must error"
        );
    }

    #[test]
    fn merge_extends_and_overrides() {
        let base = parse_yaml(DEFAULTS, "test").unwrap();
        let over = parse_yaml(
            r#"
projects:
  rust:
    lint:
      - name: Custom Linter
        cmd: my-linter .
      - name: Clippy
        cmd: cargo clippy --quiet
"#,
            "test",
        )
        .unwrap();
        let merged = merge_pair(base, over);
        let rust = merged.projects.get("rust").unwrap();
        // New command appended
        assert!(rust.lint.iter().any(|c| c.name == "Custom Linter"));
        // Existing command overridden by name, not duplicated
        let clippy = rust.lint.iter().find(|c| c.name == "Clippy").unwrap();
        assert_eq!(clippy.cmd, "cargo clippy --quiet");
        assert_eq!(rust.lint.iter().filter(|c| c.name == "Clippy").count(), 1);
        // Other commands survive
        assert!(rust.lint.iter().any(|c| c.name == "Format Check"));
        assert!(!rust.fmt.is_empty(), "fmt should survive");
    }
}
