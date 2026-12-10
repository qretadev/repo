# repo

Universal CLI for repository operations — lint, format, build, and test across
multiple programming languages, with auto-detection.

## Features

- **Auto-detection**: detects project types (Node.js, Python, Rust, Go, JVM)
- **Cross-language commands**: `lint`, `fmt`, `build`, `test` work across all detected projects
- **Context gathering**: `context` — AI-ready repo overview (git, structure, symbols, TODOs, optional analysis/audit)
- **Mix**: pack a repo into one AI-friendly file via `repomix`

## Usage

```bash
repo lint              # check light linters
repo --cost 10 lint    # all linters (including heavy ones)
repo lint --fix        # auto-fix where available
repo lint --list       # list detected linters without running
repo lint -t rust      # only a specific project type

repo fmt               # apply formatting
repo fmt --check       # check only (CI)

repo build             # build all detected projects (full builds are cost 10;
                       #   use --cost 10 to include them)

repo test              # run all tests (always "full" mode)
repo test --coverage   # with coverage (if supported)
repo test --watch      # watch mode (if supported)

repo mix               # repomix passthrough
```

## Search

`repo index` / `repo search` build and query a local, definition-aware code index:

- File discovery respects `.gitignore`/`.ignore` rules, skips hidden entries, and
  caps file size at 1 MiB (the `ignore` walker — no `rg` subprocess). The same
  walker feeds the search index, the symbol store, and `context`.
- Chunks are definition-aligned (tree-sitter): one chunk per top-level symbol,
  with the symbol breadcrumb ranked into the token stream. Languages without a
  grammar fall back to overlapping line windows.
- Indexing is incremental: an mtime diff re-chunks only changed, added, or
  removed files. `repo index --force` rebuilds from scratch.
- Retrieval is BM25 over those chunks, with identifiers pre-expanded into
  sub-tokens so `get user` matches `getUserName`. `--lang` / `--path` filter
  inside the query. No model server, no network, sub-millisecond queries.

## Evaluation & telemetry

Retrieval quality and behavior are measurable and reviewable out of the box:

- `repo eval` — runs the golden queries in `eval.yaml` (this repo ships one)
  and reports recall@k, MRR, nDCG@k, and latency percentiles. Full reports
  persist under `~/.cache/repo/evals/`;
  `repo eval --init` writes a starter spec for another repository.
- `repo metrics` — aggregates the local JSONL telemetry log
  (`~/.cache/repo/metrics/`): query counts and latency percentiles,
  zero-result queries, errors, index-build history, and eval trends.
  `--tail N` shows raw events; `--json` emits the summary.
- `repo search -v` prints each query's trace (timing and candidate count).

Recording is local-only and on by default; disable with
`observability.enabled: false` in repo.yaml (or `log_queries: false` to keep
only a query hash). Logs rotate at 10 MB.

## Global options

- `--cost N`: run commands with cost ≤ N (default 0 = lightweight only;
  10 includes heavy checks such as audits and Semgrep).
- `-v, --verbose`: show detailed output (headers, live command output).

## Supported project types

| Type    | Detection files                      | Linters             | Formatters             |
| ------- | ------------------------------------ | ------------------- | ---------------------- |
| Node.js | `package.json`                       | Oxlint/ESLint, TypeScript | Oxfmt, Prettier, ESLint --fix |
| Python  | `pyproject.toml`, `requirements.txt` | Ruff, Pylint        | Ruff format, Black     |
| Rust    | `Cargo.toml`                         | Clippy              | rustfmt                |
| Go      | `go.mod`                             | go vet, staticcheck | gofmt                  |
| JVM     | `build.gradle*`, `pom.xml`           | Checkstyle          | Spotless               |

Universal checks (when configured): Semgrep, Knip, Gitleaks, Trivy, Trufflehog,
shellcheck, markdownlint, prettier, dprint.

## Development

```bash
cargo build              # debug build
cargo run -- --help      # run via cargo
cargo fmt                # format
cargo clippy --all-targets -- -D warnings
```

## License

MIT
