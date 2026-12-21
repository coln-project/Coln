# Task runner: https://github.com/casey/just
# From repo root:
#   just              # list available recipes
#   just check           # run all package checks

generated_file_pathspecs := "':(exclude,glob)packages/coln-compiler/test/golden/basic-ir/*.ts.output/**' ':(exclude,glob)packages/coln-compiler/test/golden/*.ts.output/**' ':(exclude,glob)examples/sync-demo/src/generated/**'"

default:
    @just --list

check package:
    just -f packages/{{ package }}/justfile check

fix package:
    just -f packages/{{ package }}/justfile fix

check-haskell: (check "coln-compiler") (check "coln-cli") (check "coln-repl") (check "coln-ls") (check "fnotation") (check "diagnostician")

check-rust: (check "coln-store") (check "coln-query") (check "coln-batch") (check "coln-flir-rs") (check "coln-bouncer")

# Clippy for one target: native (this machine, the default) or wasm
lint target="native":
    just lint-{{ target }}

lint-native:
    cargo clippy --workspace --all-targets -- -D warnings

# Browser build: coln-bouncer and every crate it pulls in, without Incremental (DBSP)
lint-wasm:
    cargo clippy -p coln-bouncer --lib --no-default-features --target wasm32-unknown-unknown -- -D warnings

check-typescript: (check "coln-js-runtime")

check-licenses:
    git ls-files -z '*.[hrt]s' {{ generated_file_pathspecs }} | xargs -0 reuse lint-file

check-all: check-haskell check-rust check-typescript

fix-haskell: (fix "coln-compiler") (fix "coln-cli") (fix "coln-repl") (fix "coln-ls") (fix "fnotation") (fix "diagnostician")

fix-rust: (fix "coln-store") (fix "coln-query") (fix "coln-batch") (fix "coln-flir-rs") (fix "coln-bouncer")

fix-licenses:
    git ls-files -z '*.[hrt]s' {{ generated_file_pathspecs }} | xargs -0 reuse annotate -c "Coln contributors" -l "Apache-2.0 OR MIT"
