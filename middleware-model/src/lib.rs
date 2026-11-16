//! # Middleware Model
//!
//! Pure checking and code generation for YAML middleware models.
//!
//! This is an ordinary library (not a proc-macro crate), so it can be used
//! by the `middleware_model!` macro in `middleware-codegen`, by host tools,
//! and by a browser frontend compiled to `wasm32-unknown-unknown`. Every
//! function here is pure: text goes in, data or tokens come out, and nothing
//! touches the file system, the clock or the network.
//!
//! # Stages
//!
//! A model is checked in four stages, in this order. Each stage runs only if
//! the previous one succeeded.
//!
//! 1. [`Stage::Schema`]: the YAML is read as a JSON-compatible document and
//!    validated against the embedded `schema/model.schema.json`
//!    ([`validator`]). Every schema violation is reported, each with the
//!    JSON pointer of the offending value. YAML that cannot be read at all
//!    (malformed, or with non-string keys) is a schema-stage diagnostic
//!    without a pointer.
//! 2. [`Stage::Parse`]: the YAML is deserialised into a [`Model`]
//!    ([`parser::parse_model`]).
//! 3. [`Stage::Semantic`]: cross-reference checks the schema cannot express
//!    ([`parser::validate_model`]).
//! 4. [`Stage::Generate`]: the Rust code is generated
//!    ([`generator::generate_code_with_hash`]); the generator rejects the
//!    remaining inconsistencies (unknown ports, name collisions, inverted
//!    limits and so on).
//!
//! # API
//!
//! - [`check`] runs all four stages and returns a [`CheckedModel`] or the
//!   list of [`Diagnostic`]s of the stage that failed.
//! - [`render`] turns diagnostics into the exact text the
//!   `middleware_model!` macro puts in its `compile_error!`, so the macro
//!   and any other front end report identical messages.
//! - [`model_hash`] is the FNV-1a 64-bit hash of the model bytes; the
//!   generated module carries it as `MODEL_HASH`.
//! - [`generated_source`] formats the generated code as Rust source text for
//!   preview.
//!
//! # Features
//!
//! - `pretty` (default): [`generated_source`] and [`CheckedModel::source`]
//!   format the code with `prettyplease`. Without it they return
//!   `TokenStream::to_string` (the same tokens on one line, unformatted) and
//!   `syn` / `prettyplease` are not dependencies, which keeps them out of a
//!   size-sensitive build such as the browser frontend. [`check`],
//!   [`render`] and [`model_hash`] behave identically with or without it.
//!
//! # Traceability
//! - REQ-GEN-011: Generates Rust structs, traits and implementations
//! - REQ-GEN-012: Validates YAML against the schema
//! - REQ-LNK-001: `check` runs every stage and reports the macro's messages
//! - REQ-LNK-002: Diagnostics carry stage, pointer and message
//! - REQ-LNK-003: `model_hash` and the generated `MODEL_HASH`
//! - REQ-LNK-004: Builds for `wasm32-unknown-unknown`

use std::fmt;

use proc_macro2::TokenStream;

pub mod generator;
pub mod model;
pub mod parser;
pub mod validator;

pub use model::Model;
pub use validator::{SchemaViolation, ValidationError};

/// The pipeline stage that produced a [`Diagnostic`].
///
/// # Traceability
/// - REQ-LNK-002: Diagnostic stage
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Stage {
    /// Reading the YAML as a JSON document and validating it against the
    /// model schema.
    Schema,
    /// Deserialising the document into a [`Model`].
    Parse,
    /// Cross-reference checks on the parsed model.
    Semantic,
    /// Code generation.
    Generate,
}

/// One problem found while checking a model.
///
/// # Traceability
/// - REQ-LNK-002: Diagnostic stage, pointer and message
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    /// The stage that reported the problem.
    pub stage: Stage,
    /// JSON pointer (RFC 6901) of the offending value, for schema
    /// violations; `Some("")` is the document root. `None` when the stage
    /// does not locate its errors.
    pub pointer: Option<String>,
    /// The message, without any stage prefix.
    pub message: String,
}

impl Diagnostic {
    /// Creates a diagnostic without a pointer.
    fn unlocated(stage: Stage, message: String) -> Self {
        Self {
            stage,
            pointer: None,
            message,
        }
    }
}

impl fmt::Display for Diagnostic {
    /// Writes the diagnostic as one line of [`render`] output: located
    /// diagnostics as `` at `<pointer>`: <message> `` (the root pointer
    /// shown as `/`), others with their stage's prefix.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.pointer {
            Some(pointer) => {
                let shown = if pointer.is_empty() { "/" } else { pointer };
                write!(f, "at `{}`: {}", shown, self.message)
            }
            None => {
                let prefix = match self.stage {
                    Stage::Schema => "",
                    Stage::Parse => "Failed to parse YAML: ",
                    Stage::Semantic | Stage::Generate => "Code generation failed: ",
                };
                write!(f, "{}{}", prefix, self.message)
            }
        }
    }
}

/// A model that passed every stage of [`check`].
///
/// The fields are private so a `CheckedModel` can only come from [`check`]:
/// holding one is proof that the model is valid and generates code.
#[derive(Debug, Clone)]
pub struct CheckedModel {
    model: Model,
    hash: u64,
    tokens: TokenStream,
}

impl CheckedModel {
    /// The parsed model.
    pub fn model(&self) -> &Model {
        &self.model
    }

    /// [`model_hash`] of the checked YAML text; equal to the `MODEL_HASH`
    /// constant in the generated code.
    pub fn hash(&self) -> u64 {
        self.hash
    }

    /// The generated code, including `MODEL_HASH`.
    pub fn tokens(&self) -> &TokenStream {
        &self.tokens
    }

    /// Consumes the checked model and returns the generated code.
    pub fn into_tokens(self) -> TokenStream {
        self.tokens
    }

    /// The generated code formatted as Rust source text: `prettyplease`
    /// output with the `pretty` feature, `TokenStream::to_string` without
    /// it.
    ///
    /// # Errors
    /// As for [`generated_source`].
    pub fn source(&self) -> Result<String, String> {
        format_tokens(self.tokens.clone())
    }
}

/// Runs every stage on `yaml`: schema, parse, semantic and generate.
///
/// # Errors
/// Returns the diagnostics of the first stage that fails; the later stages
/// do not run. A schema failure reports every violation, each with its JSON
/// pointer. The other stages stop at their first problem, so they report
/// exactly one diagnostic. The list is never empty.
///
/// # Traceability
/// - REQ-LNK-001: Runs schema, parse, semantic and generate
/// - REQ-LNK-002: Reports stage, pointer and message
pub fn check(yaml: &str) -> Result<CheckedModel, Vec<Diagnostic>> {
    validator::validate_yaml(yaml).map_err(schema_diagnostics)?;
    let model =
        parser::parse_model(yaml).map_err(|e| vec![Diagnostic::unlocated(Stage::Parse, e)])?;
    parser::validate_model(&model).map_err(|e| vec![Diagnostic::unlocated(Stage::Semantic, e)])?;
    let hash = model_hash(yaml.as_bytes());
    let tokens = generator::generate_code_with_hash(&model, hash)
        .map_err(|e| vec![Diagnostic::unlocated(Stage::Generate, e)])?;
    Ok(CheckedModel {
        model,
        hash,
        tokens,
    })
}

/// Converts a schema-stage error into diagnostics.
///
/// Violations become one located diagnostic each; the other variants
/// become a single unlocated diagnostic whose message is the error's
/// display text.
fn schema_diagnostics(error: ValidationError) -> Vec<Diagnostic> {
    match error {
        ValidationError::Violations(violations) => violations
            .into_iter()
            .map(|v| Diagnostic {
                stage: Stage::Schema,
                pointer: Some(v.instance_path),
                message: v.message,
            })
            .collect(),
        other => vec![Diagnostic::unlocated(Stage::Schema, other.to_string())],
    }
}

/// Renders diagnostics as the text of the macro's `compile_error!`.
///
/// Located (schema violation) diagnostics are grouped under the header
/// `model violates schema (<n> error[s]):`, one `\n  - <diagnostic>` line
/// each, exactly as [`ValidationError`] displays them. Every unlocated
/// diagnostic follows on its own line in its [`Diagnostic`] display form,
/// for example `Code generation failed: <message>`.
///
/// # Traceability
/// - REQ-LNK-001: Single source of the macro's error text
pub fn render(diagnostics: &[Diagnostic]) -> String {
    let located: Vec<&Diagnostic> = diagnostics.iter().filter(|d| d.pointer.is_some()).collect();
    let mut lines: Vec<String> = Vec::new();
    if !located.is_empty() {
        let mut block = format!(
            "model violates schema ({} error{}):",
            located.len(),
            if located.len() == 1 { "" } else { "s" }
        );
        for d in &located {
            block.push_str(&format!("\n  - {}", d));
        }
        lines.push(block);
    }
    lines.extend(
        diagnostics
            .iter()
            .filter(|d| d.pointer.is_none())
            .map(ToString::to_string),
    );
    lines.join("\n")
}

/// FNV-1a offset basis for 64-bit hashes.
const FNV_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
/// FNV-1a prime for 64-bit hashes.
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

/// FNV-1a 64-bit hash of the exact model bytes.
///
/// No normalisation is applied: any byte change, including whitespace or
/// line endings, changes the hash.
///
/// # Traceability
/// - REQ-LNK-003: FNV-1a 64 over the exact model bytes
pub fn model_hash(yaml: &[u8]) -> u64 {
    yaml.iter().fold(FNV_OFFSET_BASIS, |hash, &byte| {
        (hash ^ u64::from(byte)).wrapping_mul(FNV_PRIME)
    })
}

/// Generates the code for `model` and formats it as Rust source text.
///
/// The text is what the `middleware_model!` macro would expand to for a
/// model file whose [`model_hash`] is `model_hash`. With the `pretty`
/// feature it is formatted with `prettyplease`; without it, it is
/// `TokenStream::to_string` of the tokens (valid Rust, but on one line).
///
/// # Errors
/// Returns the generator's message if generation fails. With the `pretty`
/// feature, also returns a message if the generated tokens do not parse as
/// a Rust file (a generator bug); without it, formatting cannot fail.
pub fn generated_source(model: &Model, model_hash: u64) -> Result<String, String> {
    format_tokens(generator::generate_code_with_hash(model, model_hash)?)
}

/// Formats generated tokens as Rust source with `prettyplease`.
///
/// # Errors
/// Returns a message if `tokens` do not parse as a Rust file.
#[cfg(feature = "pretty")]
fn format_tokens(tokens: TokenStream) -> Result<String, String> {
    let file: syn::File =
        syn::parse2(tokens).map_err(|e| format!("generated code does not parse as Rust: {}", e))?;
    Ok(prettyplease::unparse(&file))
}

/// Renders generated tokens as source text without formatting: the
/// `TokenStream::to_string` fallback used when the `pretty` feature is off.
///
/// # Errors
/// Never fails; the `Result` keeps the signature of the `pretty` variant.
#[cfg(not(feature = "pretty"))]
#[allow(clippy::unnecessary_wraps)] // same signature as the `pretty` variant
fn format_tokens(tokens: TokenStream) -> Result<String, String> {
    Ok(tokens.to_string())
}

#[cfg(test)]
// test code: a panic is a test failure, the intended reporting mechanism
#[cfg_attr(
    test,
    allow(clippy::unwrap_used, clippy::panic, clippy::indexing_slicing)
)]
mod tests {
    use super::*;

    const EXAMPLE: &str = include_str!("../../examples/attitude_controller.yaml");

    fn diagnostics(yaml: &str) -> Vec<Diagnostic> {
        match check(yaml) {
            Err(d) => d,
            Ok(_) => panic!("expected diagnostics"),
        }
    }

    /// Verifies: REQ-LNK-003
    #[test]
    fn model_hash_matches_fnv1a_vectors() {
        assert_eq!(model_hash(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(model_hash(b"a"), 0xaf63_dc4c_8601_ec8c);
        assert_eq!(model_hash(b"foobar"), 0x8594_4171_f739_67e8);
    }

    /// Verifies: REQ-LNK-003
    #[test]
    fn model_hash_is_sensitive_to_every_byte() {
        assert_ne!(
            model_hash(b"namespace: a\n"),
            model_hash(b"namespace: a\r\n")
        );
    }

    /// Verifies: REQ-LNK-001, REQ-LNK-003
    #[test]
    fn example_checks_and_carries_its_hash() {
        let checked = check(EXAMPLE).unwrap();
        assert_eq!(checked.model().namespace, "attitude_control");
        assert_eq!(checked.hash(), model_hash(EXAMPLE.as_bytes()));
        let code = checked.tokens().to_string();
        let expected = format!("pub const MODEL_HASH : u64 = {} ;", checked.hash());
        assert!(code.contains(&expected), "{}", code);
    }

    /// Verifies: REQ-LNK-002
    #[test]
    fn schema_violations_each_carry_a_pointer() {
        let d = diagnostics("version: 1\ncomponents:\n  - name: Ctrl\n    kind: reactive\n");
        assert!(d.len() >= 3, "{:?}", d);
        assert!(d.iter().all(|x| x.stage == Stage::Schema), "{:?}", d);
        let pointers: Vec<&str> = d.iter().filter_map(|x| x.pointer.as_deref()).collect();
        assert_eq!(pointers.len(), d.len());
        assert!(pointers.contains(&""), "{:?}", pointers);
        assert!(pointers.contains(&"/version"), "{:?}", pointers);
        assert!(pointers.contains(&"/components/0/kind"), "{:?}", pointers);
    }

    /// Malformed YAML is reported by the schema stage, without a pointer.
    /// Verifies: REQ-LNK-002
    #[test]
    fn malformed_yaml_is_an_unlocated_schema_diagnostic() {
        let d = diagnostics("version: [1.0\n");
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].stage, Stage::Schema);
        assert_eq!(d[0].pointer, None);
        assert!(
            d[0].message.starts_with("YAML parse error:"),
            "{}",
            d[0].message
        );
    }

    /// Verifies: REQ-LNK-002
    #[test]
    fn semantic_failure_is_a_semantic_diagnostic() {
        let yaml = include_str!(
            "../../middleware-codegen/tests/fixtures/semantic_initial_state_not_listed.yaml"
        );
        let d = diagnostics(yaml);
        assert_eq!(d.len(), 1, "{:?}", d);
        assert_eq!(d[0].stage, Stage::Semantic, "{:?}", d);
        assert_eq!(d[0].pointer, None);
        assert!(
            d[0].message.contains("Initial state 'B'"),
            "{}",
            d[0].message
        );
    }

    /// Verifies: REQ-LNK-002
    #[test]
    fn generator_failure_is_a_generate_diagnostic() {
        let yaml = "version: \"1.0\"\nnamespace: t\nmath_blocks:\n  - name: p\n    kind: pid\n    config:\n      output_min: 1.0\n      output_max: 0.0\n";
        let d = diagnostics(yaml);
        assert_eq!(
            d,
            vec![Diagnostic {
                stage: Stage::Generate,
                pointer: None,
                message: "Math block 'p': output_min 1 exceeds output_max 0".to_string(),
            }]
        );
        assert_eq!(
            render(&d),
            "Code generation failed: Math block 'p': output_min 1 exceeds output_max 0"
        );
    }

    /// The rendered schema block is exactly the validator's display text,
    /// which is what the macro reported before the crate split.
    /// Verifies: REQ-LNK-001
    #[test]
    fn rendered_schema_block_matches_validation_error_display() {
        for yaml in [
            "version: \"1.0\"\n",
            "version: 1\ncomponents:\n  - name: Ctrl\n    kind: reactive\n",
            "version: [1.0\n",
            "version: \"1.0\"\nnamespace: t\n? [a]\n: 1\n",
        ] {
            let error = validator::validate_yaml(yaml).unwrap_err();
            let expected = error.to_string();
            assert_eq!(render(&schema_diagnostics(error)), expected);
        }
    }

    /// Unlocated diagnostics follow the schema block, one per line, each
    /// with its stage prefix.
    /// Verifies: REQ-LNK-002
    #[test]
    fn render_prefixes_each_stage() {
        let d = [
            Diagnostic {
                stage: Stage::Schema,
                pointer: Some("/a".to_string()),
                message: "bad".to_string(),
            },
            Diagnostic::unlocated(Stage::Schema, "s".to_string()),
            Diagnostic::unlocated(Stage::Parse, "p".to_string()),
            Diagnostic::unlocated(Stage::Semantic, "m".to_string()),
            Diagnostic::unlocated(Stage::Generate, "g".to_string()),
        ];
        assert_eq!(
            render(&d),
            "model violates schema (1 error):\n  - at `/a`: bad\ns\nFailed to parse YAML: p\n\
             Code generation failed: m\nCode generation failed: g"
        );
        assert_eq!(render(&[]), "");
    }

    /// Verifies: REQ-GEN-011, REQ-LNK-003
    #[cfg(feature = "pretty")]
    #[test]
    fn generated_source_is_formatted_rust() {
        let checked = check(EXAMPLE).unwrap();
        let source = generated_source(checked.model(), checked.hash()).unwrap();
        assert!(source.contains("pub mod attitude_control {"), "{}", source);
        let expected = format!("pub const MODEL_HASH: u64 = {};", checked.hash());
        assert!(source.contains(&expected), "{}", source);
        assert_eq!(checked.source().unwrap(), source);
    }

    /// Fault: a model the generator rejects has no source.
    #[test]
    fn generated_source_reports_generator_errors() {
        let yaml = "version: \"1.0\"\nnamespace: t\nmath_blocks:\n  - name: p\n    kind: pid\n    config:\n      output_min: 1.0\n      output_max: 0.0\n";
        let model = parser::parse_model(yaml).unwrap();
        let err = generated_source(&model, 0).unwrap_err();
        assert!(err.contains("output_min"), "{}", err);
    }

    /// Fault: tokens that are not a Rust file cannot be formatted.
    #[cfg(feature = "pretty")]
    #[test]
    fn unparsable_tokens_are_an_error() {
        let err = format_tokens(quote::quote! { fn }).unwrap_err();
        assert!(err.contains("does not parse"), "{}", err);
    }

    /// Verifies: REQ-GEN-011, REQ-LNK-003
    ///
    /// Runs only with the `pretty` feature off.
    ///
    /// Without `pretty` the source is exactly `TokenStream::to_string` of
    /// the checked tokens, so it still names the module and `MODEL_HASH`.
    #[cfg(not(feature = "pretty"))]
    #[test]
    fn generated_source_without_pretty_is_token_string() {
        let checked = check(EXAMPLE).unwrap();
        let source = generated_source(checked.model(), checked.hash()).unwrap();
        assert_eq!(source, checked.tokens().to_string());
        assert_eq!(checked.source().unwrap(), source);
        assert!(source.contains("pub mod attitude_control {"), "{}", source);
        let expected = format!("pub const MODEL_HASH : u64 = {}", checked.hash());
        assert!(source.contains(&expected), "{}", source);
        assert!(!source.contains('\n'), "unformatted source is one line");
    }

    /// Without `pretty`, tokens that are not a Rust file are still rendered:
    /// the fallback does not parse them.
    #[cfg(not(feature = "pretty"))]
    #[test]
    fn unformatted_fallback_does_not_parse() {
        assert_eq!(format_tokens(quote::quote! { fn }).unwrap(), "fn");
    }
}
