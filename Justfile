# repo — task entry points. Recipes target the `repo` package explicitly
# (-p repo) so they behave the same in a standalone checkout and when
# this crate is nested inside a parent cargo workspace.

default:
    @just --list

build:
    cargo build -p repo

test:
    cargo test -p repo

lint:
    cargo fmt -p repo -- --check
    cargo clippy -p repo --all-targets -- -D warnings

fmt:
    cargo fmt -p repo

antipat:
    cargo run -p repo --quiet -- antipat

install:
    cargo install --path . --force

clean:
    cargo clean -p repo
