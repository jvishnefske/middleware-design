//! The `MODEL_HASH` constant emitted by the macros.
//!
//! The example model is expanded from its file and an inline model from its
//! literal; in both cases the generated `MODEL_HASH` must equal
//! `middleware_model::model_hash` of the exact text the macro read. The
//! example has components, so the `middleware` runtime (a dev-dependency of
//! this crate) must be in scope for the expansion to compile.
//!
//! # Traceability
//! - REQ-LNK-003: The macro emits `MODEL_HASH` equal to `model_hash`

// The path is relative to this file, like `include_str!`.
middleware_codegen::middleware_model!("../../examples/attitude_controller.yaml");

middleware_codegen::middleware_model_inline! {"version: \"1.0\"\nnamespace: \"hash_inline\"\n"}

/// Verifies: REQ-LNK-003
#[test]
fn file_model_hash_matches_model_bytes() {
    let bytes = include_bytes!("../../examples/attitude_controller.yaml");
    assert_eq!(
        attitude_control::MODEL_HASH,
        middleware_model::model_hash(bytes)
    );
}

/// Verifies: REQ-LNK-003
#[test]
fn inline_model_hash_matches_literal_bytes() {
    assert_eq!(
        hash_inline::MODEL_HASH,
        middleware_model::model_hash(b"version: \"1.0\"\nnamespace: \"hash_inline\"\n")
    );
}
