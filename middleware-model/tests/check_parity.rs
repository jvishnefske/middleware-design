//! Parity between [`middleware_model::check`] and the `middleware_model!`
//! macro.
//!
//! Every trybuild compile-fail case in `middleware-codegen/tests/ui/*.rs`
//! names a model, either as a path to a fixture YAML file or as an inline
//! literal. This test runs that model through `check` and asserts that
//! [`middleware_model::render`] of the diagnostics is exactly the error
//! message committed in the case's `.stderr` file, after undoing the
//! indentation rustc adds to continuation lines.
//!
//! Cases that fail for reasons outside the model are skipped: a missing
//! model file (the file-system error comes from the macro wrapper) and a
//! non-literal macro argument (rejected by `syn` before any model exists).
//! The skipped set is asserted, so a new case can never be skipped silently.
//!
//! # Traceability
//! - REQ-LNK-001: `check` reports the same messages as the macro

// test code: a panic is a test failure, the intended reporting mechanism
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]

use std::path::{Path, PathBuf};

use middleware_model::{check, render};

/// Cases whose failure is not a property of the model, with the reason.
const SKIPPED: [(&str, &str); 2] = [
    ("input_missing_file", "the model file does not exist"),
    (
        "input_not_string_literal",
        "the macro argument is not a string literal",
    ),
];

/// Indentation rustc puts before continuation lines of a multi-line
/// message: the width of `error: `.
const CONTINUATION_INDENT: &str = "       ";

/// The model a compile-fail case names, or `None` if it names none.
enum CaseModel {
    /// YAML text read from the fixture file or the inline literal.
    Yaml(String),
    /// The case does not reach the model checks; the reason is attached.
    Skip(&'static str),
}

fn ui_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../middleware-codegen/tests/ui")
}

/// Extracts the model from the single macro invocation in `case`.
fn case_model(case: &Path) -> CaseModel {
    let source = std::fs::read_to_string(case).unwrap();
    let file = syn::parse_file(&source).unwrap();
    let mac = file
        .items
        .iter()
        .find_map(|item| match item {
            syn::Item::Macro(m) => Some(&m.mac),
            _ => None,
        })
        .unwrap_or_else(|| panic!("{}: no macro invocation", case.display()));
    let Ok(lit) = mac.parse_body::<syn::LitStr>() else {
        return CaseModel::Skip("not a string literal");
    };
    let is_inline = mac
        .path
        .segments
        .last()
        .is_some_and(|s| s.ident == "middleware_model_inline");
    if is_inline {
        return CaseModel::Yaml(lit.value());
    }
    let path = case.parent().unwrap().join(lit.value());
    match std::fs::read_to_string(&path) {
        Ok(yaml) => CaseModel::Yaml(yaml),
        Err(_) => CaseModel::Skip("model file missing"),
    }
}

/// The first error message in a `.stderr` file, as the macro produced it.
fn stderr_message(stderr: &str) -> String {
    let mut lines = stderr.lines();
    let first = lines
        .next()
        .and_then(|l| l.strip_prefix("error: "))
        .expect("stderr starts with `error: `");
    let mut message = first.to_string();
    for line in lines.take_while(|l| !l.starts_with(" --> ")) {
        message.push('\n');
        message.push_str(line.strip_prefix(CONTINUATION_INDENT).unwrap_or(line));
    }
    message
}

/// Verifies: REQ-LNK-001
#[test]
fn check_reports_the_macro_message_for_every_compile_fail_case() {
    let mut cases: Vec<PathBuf> = std::fs::read_dir(ui_dir())
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|x| x == "rs"))
        .collect();
    cases.sort();
    assert!(cases.len() > SKIPPED.len(), "no cases found");

    let mut skipped: Vec<String> = Vec::new();
    let mut compared = 0_usize;
    for case in &cases {
        let name = case.file_stem().unwrap().to_str().unwrap().to_string();
        let yaml = match case_model(case) {
            CaseModel::Yaml(yaml) => yaml,
            CaseModel::Skip(why) => {
                println!("skipping {}: {}", name, why);
                skipped.push(name);
                continue;
            }
        };
        let diagnostics = match check(&yaml) {
            Err(d) => d,
            Ok(_) => panic!("{}: check accepted a compile-fail model", name),
        };
        let stderr = std::fs::read_to_string(case.with_extension("stderr")).unwrap();
        assert_eq!(
            render(&diagnostics),
            stderr_message(&stderr),
            "{}: check and the macro disagree",
            name
        );
        compared += 1;
    }

    let expected: Vec<&str> = SKIPPED.iter().map(|(n, _)| *n).collect();
    assert_eq!(skipped, expected, "unexpected set of skipped cases");
    assert_eq!(compared + SKIPPED.len(), cases.len());
}

/// The continuation indentation is undone, so a multi-line message
/// compares exactly.
#[test]
fn stderr_message_joins_continuation_lines() {
    let stderr = "error: head:\n         - at `/a`: x\n --> f.rs:1:1\n  |\n";
    assert_eq!(stderr_message(stderr), "head:\n  - at `/a`: x");
}
