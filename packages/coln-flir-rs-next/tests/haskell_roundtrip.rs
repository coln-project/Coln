// SPDX-FileCopyrightText: 2026 Coln contributors
//
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Checks that FLIR printed by the Haskell implementation (`coln-flir`) is read
//! by this crate and printed back byte-for-byte identically. Since the Haskell
//! tests check that Haskell reads its own printed FLIR back to the same syntax
//! tree, this means that FLIR roundtrips from Haskell, through Rust, and back.
//!
//! The FLIR comes from:
//!
//! - the golden outputs of the Coln compiler (`coln-compiler/test/golden`),
//!   which contain the FLIR of each realm in a ```` ```flir ```` block, and
//! - randomly generated corpora (`coln-flir/test/golden/corpus-*`), which
//!   exercise escapes, unusual names, and extreme values.

use coln_flir_rs_next::datum::{Datum, ToData, ToDatum};
use coln_flir_rs_next::deserialize::{FromData, FromDatum};
use coln_flir_rs_next::flir::{Query, Schema};
use coln_flir_rs_next::printer::print_data;
use coln_flir_rs_next::reader::read_data;
use coln_flir_rs_next::{print_flir, print_many_flir, read_flir, read_many_flir};
use std::path::{Path, PathBuf};

fn packages_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..")
}

fn read_file(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

/// The contents of a golden file, without its final newline.
fn corpus(name: &str) -> String {
    let text = read_file(&packages_dir().join("coln-flir/test/golden").join(name));
    text.strip_suffix('\n').unwrap_or(&text).to_string()
}

fn output_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display())) {
        let path = entry.unwrap().path();
        if path.is_dir() {
            output_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "output") {
            out.push(path);
        }
    }
}

/// The ```` ```flir ```` blocks in the compiler's golden outputs.
fn golden_flir_blocks() -> Vec<(PathBuf, String)> {
    let mut files = Vec::new();
    output_files(
        &packages_dir().join("coln-compiler/test/golden"),
        &mut files,
    );
    files.sort();
    let mut blocks = Vec::new();
    for file in files {
        let text = read_file(&file);
        let mut lines = text.lines();
        while lines.by_ref().any(|l| l == "```flir") {
            let block: Vec<&str> = lines.by_ref().take_while(|l| *l != "```").collect();
            blocks.push((file.clone(), block.join("\n")));
        }
    }
    blocks
}

/// Check that `src` reads as a schema that prints back as `src`, and that the
/// schema survives conversion to data and back.
fn check_schema(what: &str, src: &str) {
    let schema: Schema = read_flir(src).unwrap_or_else(|e| panic!("{what}: {e}"));
    let printed = print_flir(&schema);
    if printed != src {
        let line = printed
            .lines()
            .zip(src.lines())
            .position(|(a, b)| a != b)
            .unwrap_or(printed.lines().count().min(src.lines().count()));
        panic!(
            "{what}: printed differently from line {}:\n--- haskell\n{}\n--- rust\n{}",
            line + 1,
            src.lines()
                .skip(line)
                .take(5)
                .collect::<Vec<_>>()
                .join("\n"),
            printed
                .lines()
                .skip(line)
                .take(5)
                .collect::<Vec<_>>()
                .join("\n"),
        );
    }
    let data = schema.to_data();
    assert_eq!(Schema::from_data(&data).as_ref(), Ok(&schema), "{what}");
}

/// Check that `src` reads as a bunch of queries that prints back as `src`, and
/// that the schema survives conversion to data and back.
fn check_queries(what: &str, src: &str) {
    let queries: Vec<Query> = read_many_flir(src).unwrap_or_else(|e| panic!("{what}: {e}"));
    let printed = print_many_flir(&queries);
    if printed != src {
        let line = printed
            .lines()
            .zip(src.lines())
            .position(|(a, b)| a != b)
            .unwrap_or(printed.lines().count().min(src.lines().count()));
        panic!(
            "{what}: printed differently from line {}:\n--- haskell\n{}\n--- rust\n{}",
            line + 1,
            src.lines()
                .skip(line)
                .take(5)
                .collect::<Vec<_>>()
                .join("\n"),
            printed
                .lines()
                .skip(line)
                .take(5)
                .collect::<Vec<_>>()
                .join("\n"),
        );
    }
    let data = queries.iter().map(|q| q.to_datum()).collect::<Vec<_>>();
    let deser_queries = data
        .iter()
        .map(Query::from_datum)
        .collect::<Result<Vec<_>, _>>();
    assert_eq!(deser_queries.as_ref(), Ok(&queries), "{what}");
}

#[test]
fn compiler_golden_flir_roundtrips() {
    let blocks = golden_flir_blocks();
    // Guard against silently testing nothing if the golden files move.
    assert!(
        blocks.len() > 100,
        "only found {} flir blocks",
        blocks.len()
    );
    for (file, block) in &blocks {
        check_schema(&file.display().to_string(), block);
    }
}

#[test]
fn schema_corpus_roundtrips() {
    let src = corpus("corpus-schema.flir");
    check_schema("corpus-schema.flir", &src);
}

#[test]
fn data_corpus_roundtrips() {
    let src = corpus("corpus-data.sexp");
    let data: Vec<Datum> = read_data(&src).unwrap().iter().map(Datum::strip).collect();
    assert!(data.len() >= 300);
    let printed = print_data(&data);
    assert!(printed == src, "corpus-data.sexp printed differently");
    let reread: Vec<Datum> = read_data(&printed)
        .unwrap()
        .iter()
        .map(Datum::strip)
        .collect();
    assert_eq!(reread, data);
}

#[test]
fn query_corpus_roundtrips() {
    let src = corpus("corpus-queries.flir");
    check_queries("corpus-queries.flir", &src);
}
