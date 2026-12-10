# Formal verification

Run `safewrap scripts/verify.sh` from the repository root on x86-64 Linux, or
`scripts/verify.sh` in an equivalent isolated environment. The proof gate is
opt-in. Cargo builds and default CI do not invoke it.

The gate uses Lean 4.36.0, Lake 5.0.0, Aeneas
`nightly-2026.11.22-2e3d448`, Charon 0.1.322 (`9e193f03`), its
`nightly-2026-09-17` Rust sysroot, and Mathlib v4.36.0. It expects the
prebuilt backend under `/usr/local/share/aeneas/backends/lean`. Keep that
installation read-only. The gate uses the committed Lake manifest to locate
its cached dependencies, with fresh local output for each run.

## Proofs about extracted production Rust

| Theorem | Guarantee |
| --- | --- |
| `header_roundtrip` | The shared codec emits channel LE bytes, kind, then length LE bytes, and decodes that header back to the original fields. |
| `read_frame_refines` | From any cursor within the buffer, `read_frame` in `shared/frame_header.rs`, which both streaming decoders call, matches the byte-list specification. Short headers and incomplete payloads ask for more input, oversized lengths are reported as soon as the header is available, and complete frames return the exact channel, kind, payload bytes and next cursor. The decoders' `next_frame` wrappers, which map these results to their own errors and cursors, are not extracted; their sources are hash-pinned for review. |
| `read_frame_progress` | On success, the cursor advances by the nine-byte header and the returned payload length and stays within the buffer. A zero-length payload still advances the cursor. |
| `integer_millis_exact` | For every `i64`, the integer duration conversion returns exactly 1,000 milliseconds per second when the value is nonnegative and the product fits in a `u64`, and `None` otherwise. That the config parser turns `None` into a configuration error is covered by a Rust test, not by the proof. |
| `payload_end_exact` | Both streaming codecs can obtain a payload endpoint exactly when the declared length is at most 16 MiB and the whole payload is available. The arithmetic cannot overflow. |
| `field_end_exact` | The server's fixed-width readers get the exact endpoint for any offset and width that fit in the enclosing buffer. Invalid spans return `None` without arithmetic failure. |
| `history_rows_bounded` | All grid widths, including zero, produce the documented history chunk formula clamped to 16–4096 rows. |
| `id_block_exact` | With a nonzero block width and a number at or above the start, the terminal ID encoder's block test agrees with the unbounded arithmetic formula. |
| `escape_exact`, `string_terminator_exact`, `string_hold_exact` | ESC restarts, introducers, intermediate length limits, OSC BEL/ST termination and incomplete string retention agree with the byte and length rules. |
| `admission_exact` | The admission decision gives address validation priority, refuses full validated-source buckets or banned sources on cooldown, and calls for eviction when the transport is full. |
| `global_budget_exact`, `terminal_budget_exact` | One more successful app notification fits the supplied rolling counts exactly when the result stays within six globally and three for the terminal. |
| `scrollback_clamp_exact` | Every stored scrollback count is clamped to 500–100,000, preserving in-range counts. |

Extraction uses the runtime source files listed in `verification/Roots.rs`.
It relies on Charon, Aeneas and their Rust standard-library semantics,
including integer, fixed-array and byte-slice operations. The project supplies no
external function stubs.

## Abstract models and boundaries

`framed_strict_prefix` and `framed_payload_and_remainder` apply the byte-list
specification used by `read_frame_refines` to an encoded frame. Every proper
prefix of a legal frame is incomplete. With the whole frame present, decoding
returns that frame and leaves all following bytes. These statements assume
the header's declared length equals the encoded payload length and is within
16 MiB.

`Models.lean` checks transition invariants for the decoder cursor and field
slices, scanner retained lengths, admission counts, and the notification
window and spacing. Source hashes tie the models to the Rust wrappers
reviewed alongside them. `decoder_chunks` shows that arbitrary appends with
optional compaction preserve the exact unread byte sequence and a valid
cursor. The model treats each append, clear or drain as a list operation. It
assumes a valid initial cursor and does not cover allocation or the Rust
`Vec` wrappers, their compaction triggers, or the async read loops.

The remaining transition rules assume valid initial state, correct
cursor/count inputs, atomic ticket updates, and finite forward time for
notification age and ordering, as supplied by the app core tick. The slot
model applies the per-IP cap to validated sources. The notification window
model uses integer milliseconds and does not model float rounding or clocks.

## Remaining proof boundaries

- Map bookkeeping, eviction choice and notification ranking need collection
  invariants linking the candidate iterators to the live maps and counters.
  Eventual notification delivery would also need assumptions about arrivals,
  eligibility and ticks. The existing budget and admission proofs cover
  individual decisions.
- The full terminal ID text parser, textual size parsing and pairing-link
  parsing still depend on Rust string operations and library parsers. The
  integer duration proof starts at the parsed TOML integer. Floating-point
  duration conversion and its rounding remain outside the gate.
- Key datagram parsing, read-only dispatch, pairing/auth and handover span
  distinct transport, authorization and session paths. Establishing
  end-to-end properties would require tracking authenticated identity,
  channel ownership, and how concurrent events change state. Conformance
  tests cover representative Linux paths, including read-only keys,
  datagram ordering and handover.
- Async I/O, TLS/QUIC, the Ghostty FFI, OS delivery, GUI and floating-point
  layout rely on their runtime or test coverage.

## Updating the proofs

Regenerate with `safewrap scripts/verify.sh --refresh-generated` after an
intentional change to a Rust proof root. Review the generated diff, any
changed model-source hashes, and the theorem statements. Run the default
gate and request independent review. The gate checks regenerated sources,
the Lean module list, model-source hashes and transitive dependencies
against its recorded headline audit output. The only allowed dependencies
are Lean’s core logical axioms `propext`, `Classical.choice` and `Quot.sound`.
