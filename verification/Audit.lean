import ReginaVerify.Extracted
import ReginaVerify.Models
import Lean.Util.CollectAxioms

open Lean in
run_cmd do
  let env ← getEnv
  let projectModules := #[`ReginaVerify.Types, `ReginaVerify.Funs,
    `ReginaVerify.Extracted, `ReginaVerify.Models]
  let allowed := #[`propext, `Classical.choice, `Quot.sound]
  for entry in env.constants.toList do
    let declName := entry.1
    if let some idx := env.getModuleIdxFor? declName then
      if projectModules.contains env.header.moduleNames[idx]! then
        for dependency in ← collectAxioms declName do
          unless allowed.contains dependency do
            throwError "{declName} uses forbidden dependency {dependency}"

#print axioms ReginaVerify.header_roundtrip
#print axioms ReginaVerify.payload_end_exact
#print axioms ReginaVerify.field_end_exact
#print axioms ReginaVerify.history_rows_bounded
#print axioms ReginaVerify.id_block_exact
#print axioms ReginaVerify.escape_exact
#print axioms ReginaVerify.string_terminator_exact
#print axioms ReginaVerify.string_hold_exact
#print axioms ReginaVerify.admission_exact
#print axioms ReginaVerify.global_budget_exact
#print axioms ReginaVerify.terminal_budget_exact
#print axioms ReginaVerify.scrollback_clamp_exact
#print axioms ReginaVerify.Model.decoder_cursor
#print axioms ReginaVerify.Model.field_slice_in_bounds
#print axioms ReginaVerify.Model.admission_caps
#print axioms ReginaVerify.Model.scanner_buffer
#print axioms ReginaVerify.Model.notification_window
#print axioms ReginaVerify.Model.notification_spacing
#print axioms ReginaVerify.read_frame_refines
#print axioms ReginaVerify.read_frame_progress
#print axioms ReginaVerify.framed_payload_and_remainder
#print axioms ReginaVerify.framed_strict_prefix
#print axioms ReginaVerify.Model.decoder_chunks
#print axioms ReginaVerify.integer_millis_exact
