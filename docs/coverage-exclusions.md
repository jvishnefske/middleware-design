# Structural Coverage: Results and Justified Gaps

This document records the structural coverage result required by ISO 26262-6 Table 9 (unit level). At ASIL B, branch coverage is the highly recommended metric. It is measured by `cargo xtask coverage`, which runs `cargo llvm-cov --branch` on the pinned toolchain `nightly-2025-09-08` over the `middleware`, `middleware-model`, `middleware-codegen`, `middleware-link`, `middleware-device`, `device-sim` and `web-core` packages. The last four are QM tooling for the device link and the web frontend (`design.md` section 9), measured to the same thresholds. The command writes the HTML report to `target/coverage/html/index.html` and the JSON summary to `target/coverage/summary.json`, and it fails below the thresholds in `xtask/src/coverage.rs`.

## Result

At the time the gate was introduced, coverage was 96.78% of branches (271 of 280) and 98.94% of lines (7035 of 7110, counted after `cargo fmt`, which put assertion-message arguments on lines of their own that only run when a test fails). Before requirements-based testing the figures were 71.81% branches and 93.02% lines. The gate thresholds are 96.50% branches and 98.90% lines.

With the device link and web tooling crates added, coverage is 98.16% of branches (534 of 544) and 98.97% of lines (10624 of 10734).

Merged across all instantiations and test binaries, every branch in non-test (production) code is covered. Each of the 10 uncovered branches in the merged summary is listed below with its justification.

## Uncovered branches in test code (8)

These are not production code. They are the short-circuit side of an `&&` inside an assertion, or a defensive fallback in a test helper. A test reaching them would mean the test had already failed.

- `middleware-model/src/generator.rs`, test `enum_conversion_is_a_match_not_a_cast`: the second operand of an `&&` assertion.
- `middleware-model/src/generator/state_machine.rs`, multi-machine output test: the second operand of an `&&` assertion.
- `middleware-model/src/validator.rs`, test `every_schema_object_is_closed`: the failure branch of the walk, which would report an open object schema.
- `middleware/src/control/filters.rs`, tests `test_lowpass_from_cutoff` and `test_highpass_from_cutoff`: the second operand of the alpha range assertions (2 branches).
- `middleware/src/state_machine/machine.rs`, call-recording test helper: the `None` side of a bounds-checked `get`, used because indexing is denied by the coding guidelines.
- `middleware/src/telemetry/buffer.rs`, two size assertions in tests: the second operand of an `&&` assertion (2 of the 3 uncovered branches in this file).

## Uncovered branches that are tool artefacts (2)

- `middleware/src/telemetry/buffer.rs`, the `e.is_write()` decision in `TelemetryBuffer::encode`. The buffer is generic over its capacity, and llvm-cov counts the decision once per monomorphised instantiation. The overflow tests take the true side, and `test_non_write_error_is_encode_error` takes the false side. They use different capacities, so in the merged summary each instantiation shows one side as untaken. Both outcomes of the source-level decision are exercised.
- `web-core/src/ring.rs`, the `N == 0` decision in `Ring::push`. `N` is a const generic, so each instantiation takes only one side: `zero_capacity_ring_stays_empty` takes the true side and `push_beyond_capacity_keeps_the_newest_n` the false side. The early `return self;` it guards is counted as an uncovered line for the same reason.

## Uncovered lines in the device link and web tooling

Every branch in these crates is covered. The lines below are not, and are not reachable by a test:

- `middleware-link/src/protocol.rs`, the `#[derive(Encode, Decode)]` lines of the protocol messages. rustc gives each derived `encode` and `decode` a one-character region at the derive token that always counts zero, although the round-trip tests call those functions. The same artefact shows on the derive lines of `middleware/src/telemetry/messages.rs`.
- `middleware-link/src/protocol.rs`, `encode_frame`: the closure mapping a payload encode error. Every link payload is at most 30 bytes, the scratch buffer is 64 bytes, and the derived encoders fail only on a write, so it cannot run.
- `middleware-link/src/ws/frame.rs`, `encode_frame`: the error closure of `u64::try_from` on a `usize` length, which cannot fail on any target Rust supports.
- `middleware-link/src/ws/frame.rs` and `ws/handshake.rs`, the test helper `complete`: its `panic!` arm runs only after a test has failed.
- `middleware-device/src/fsm.rs`, `apply_event`: the hook-error arm. The hooks' error type is `Infallible`, so the arm only matches the type away.
- `middleware-device/src/lib.rs`, the `middleware_model!` invocation line, to which llvm-cov attributes all generated code, including generated items the device core does not call.
- `tools/device-sim/src/session.rs`, `handshake`: the error arm after `write_upgrade_response`, which fails only when the buffer is too small, and the buffer is exactly `UPGRADE_RESPONSE_LEN`.
- `tools/device-sim/src/server.rs`, `serve`: the `Err` arm of thread creation, and the non-transient and transient `accept` error arms. These run only on operating-system errors. llvm-cov reports the `accept` arms as executed with an underflowed counter, because test servers are still blocked in `accept` when the test process exits; they are in fact not exercised. The error classification is unit tested through `is_transient_accept_error`.
- `tools/device-sim/src/main.rs`, `main`: the lines after binding. `serves_hello_on_printed_address` runs them in the real binary, but that process serves until it is killed, and coverage data is written only on a normal exit.

## Code not visible to the coverage tool

The schema validator, parser, semantic checks and code generator live in `middleware-model`, an ordinary library. Its unit tests and integration tests call these pure functions directly, so they are instrumented and measured like any other library code, including every rejection branch. Only the proc-macro wrapper in `middleware-codegen/src/lib.rs` is not fully visible to the coverage tool. Code that runs inside rustc while `middleware_model!` expands does not contribute coverage data to the test binaries, and that includes the `#[proc_macro]` entry points. The entry points contain no decisions: their logic lives in `expand_model_file` and `expand_model_text`, which the crate's unit tests call directly. The proc-macro dynamic library, with the copy of `middleware-model` linked into it, is itself instrumented during the coverage build. It only ever expands the valid models used by the integration tests, so its per-binary records show rejection branches as untaken. The merged summary takes the union with the direct tests, which is why the `middleware-model` files report full branch coverage. The compile-fail suite (`middleware-codegen/tests/compile_fail.rs`) verifies the end-to-end behaviour through rustc.

The coverage build prints "function basic block count change detected (counter mismatch)" warnings for functions of the third-party `syn` crate. They come from `syn` being compiled twice with different instrumentation (as a dependency of the proc macro and of the test binaries). `syn` is also a dependency of `middleware-model`, which uses it to format the source preview. They concern third-party code only and do not affect the figures for this workspace's files.

## Defensive code that cannot fail

The following checks are kept as defence in depth. They have no uncovered branch in the merged summary, but their failure arms cannot be reached from valid inputs. They are listed so that a reviewer does not mistake them for missing tests.

- `middleware/src/types/bounded.rs`, `append_bytes`: `checked_add` on the length cannot overflow, because the length is at most the capacity and a slice length is at most `isize::MAX`.
- `middleware-model/src/generator/naming.rs`, `to_pascal_case`: the empty-part arm is unreachable because empty parts are filtered out first.
- `middleware-model/src/validator.rs`: the `Display` `write!` error arm only fails if the formatter fails. The embedded-schema compile error is checked by `embedded_schema_compiles`.
- `middleware-model/src/generator/component.rs`: the component index conversion to `u16` would need more than 65,535 components.
- `middleware-model/src/lib.rs`, `check`: the parse-failure arm after schema validation cannot be reached, because the schema types every key. `parse_model`'s error is unit tested directly in `parser.rs`, and the rendering of a parse-stage diagnostic is unit tested by `render_prefixes_each_stage`.
- `web-core/src/state.rs`, `apply`: the fallback arm for a `Hello` that arrives when the connection is not `Connected`. `apply` is only called after `receive` has checked that the connection is `Connected`.
- `middleware-model/src/lib.rs`, `format_tokens`: the generator always emits a parsable Rust file. The failure arm is unit tested with hand-written tokens in `unparsable_tokens_are_an_error`.

## Not measured

- **MC/DC:** not measured. It is highly recommended only at ASIL D (see `design.md`, Known deviations).
- **`checks/nostd-gen`:** excluded from the coverage run. It contains no library logic, and its platform tests need the `thumbv6m-none-eabi` target, which the pinned nightly does not have installed.
- **`xtask`:** host-only build automation, not delivered code, so it is excluded.
