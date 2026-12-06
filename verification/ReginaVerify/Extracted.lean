import ReginaVerify.Funs

open Aeneas Aeneas.Std
open regina_verify

namespace ReginaVerify
private theorem checked_add {ty} (x y : UScalar ty) (h : x.val + y.val < 2 ^ ty.numBits) :
    ∃ z, x + y = Result.ok z ∧ z.val = x.val + y.val := by
  refine ⟨UScalar.ofNatCore _ h, ?_, UScalar.ofNatCore_val_eq h⟩
  simp [HAdd.hAdd, UScalar.add, UScalar.tryMk, UScalar.tryMkOpt, Result.ofOption]
  split_ifs with h'
  · rfl
  · exact (h' h).elim

private theorem checked_sub {ty} (x y : UScalar ty) (h : y.val ≤ x.val) :
    ∃ z, x - y = Result.ok z ∧ z.val = x.val - y.val := by
  have small : x.val - y.val < 2 ^ ty.numBits := by have := x.hBounds; omega
  refine ⟨⟨BitVec.ofNat _ (x.val - y.val)⟩, ?_, ?_⟩
  · simp [HSub.hSub, UScalar.sub, Nat.not_lt.mpr h]
  · change (x.val - y.val) % (2 ^ ty.numBits) = x.val - y.val
    exact Nat.mod_eq_of_lt small


theorem payload_end_exact (available len : Usize) :
    ∃ endPos : Option Usize, wire_header.payload_end available len = .ok endPos ∧
      endPos.map (·.val) =
        if len.val ≤ 16777216 ∧ 9 + len.val ≤ available.val
        then some (9 + len.val) else none := by
  unfold wire_header.payload_end wire_header.MAX_PAYLOAD wire_header.HEADER
  by_cases large : 16777216 < len.val
  · simp [large, Nat.not_le.mpr large]
  · have limit : 9 + len.val < 2 ^ UScalarTy.Usize.numBits := by
      rcases System.Platform.numBits_eq with h | h <;> simp [h] <;> omega
    obtain ⟨sum, hs, hv⟩ := checked_add 9#usize len (by simpa using limit)
    have hv' : sum.val = 9 + len.val := by simpa using hv
    by_cases fits : 9 + len.val ≤ available.val
    · simp [large, Nat.le_of_not_gt large, hs, hv', fits, Nat.not_lt.mpr fits]
    · simp [large, Nat.le_of_not_gt large, hs, hv', fits, Nat.lt_of_not_ge fits]

theorem field_end_exact (available offset width : Usize) :
    ∃ endPos : Option Usize, frame_bounds.field_end available offset width = .ok endPos ∧
      endPos.map (·.val) =
        if offset.val + width.val ≤ available.val
        then some (offset.val + width.val) else none := by
  unfold frame_bounds.field_end
  by_cases outside : available.val < offset.val
  · have invalid : ¬offset.val + width.val ≤ available.val := by omega
    simp [outside, invalid]
  · obtain ⟨left, hl, hleft⟩ := checked_sub available offset (by omega)
    simp [outside, hl, hleft]
    by_cases large : available.val - offset.val < width.val
    · have invalid : ¬offset.val + width.val ≤ available.val := by omega
      simp [large, invalid]
    · have fits : offset.val + width.val ≤ available.val := by omega
      have max := available.hBounds
      obtain ⟨sum, hs, hv⟩ := checked_add offset width (by omega)
      simp [large, fits, hs, hv]

theorem history_rows_bounded (cols : U16) :
    ∃ rows : U32, frame_bounds.history_rows_per_chunk cols = .ok rows ∧
      rows.val = min 4096 (max 16 (32768 / max 1 cols.val)) := by
  unfold frame_bounds.history_rows_per_chunk
  let width := if cols = 0#u16 then 1#u32 else UScalar.cast .U32 cols
  have hw : width.val = max 1 cols.val := by
    by_cases h : cols = 0#u16
    · simp [width, h]
    · have nz : cols.val ≠ 0 := by
        intro z
        apply h
        apply UScalar.eq_of_val_eq
        simpa using z
      simp [width, h, max_eq_right (show 1 ≤ cols.val by omega)]
  have he : (if cols = 0#u16 then .ok 1#u32 else .ok (UScalar.cast .U32 cols)) =
      (Result.ok width : Result U32) := by
    unfold width
    split <;> rfl
  rw [he]
  obtain ⟨q, hq, hv⟩ := UScalar.div_spec 32768#u32 (y := width) (by rw [hw]; omega)
  simp [hq]
  have hqv : q.val = 32768 / max 1 cols.val := by simpa [hw] using hv
  rw [← hqv]
  by_cases lo : q.val < 16
  · simp [lo, max_eq_left (show q.val ≤ 16 by omega)]
  · by_cases hi : 4096 < q.val
    · simp [lo, hi, max_eq_right (show 16 ≤ q.val by omega), min_eq_left (show 4096 ≤ q.val by omega)]
    · simp [lo, hi, max_eq_right (show 16 ≤ q.val by omega), min_eq_right (show q.val ≤ 4096 by omega)]

theorem id_block_exact (n start width : U64)
    (ordered : start.val ≤ n.val) (nonzero : width.val ≠ 0) :
    ids.in_block n start width = .ok (decide (n.val < start.val + 9 * width.val)) := by
  unfold ids.in_block
  obtain ⟨offset, ho, hv⟩ := checked_sub n start ordered
  obtain ⟨q, hq, hqv⟩ := UScalar.div_spec offset (y := width) nonzero
  simp [ho, hq, hqv, hv]
  rw [Nat.div_lt_iff_lt_mul (Nat.pos_of_ne_zero nonzero)]
  omega

theorem escape_exact (held : Usize) (b : U8) :
    scanner.escape_byte held b = .ok (
      if b = 27#u8 then .Restart
      else if held.val = 1 ∧ b = 91#u8 then .Csi
      else if held.val = 1 ∧ (b = 93#u8 ∨ b = 80#u8 ∨ b = 95#u8 ∨ b = 94#u8 ∨ b = 88#u8)
      then .String
      else if 32 ≤ b.val ∧ b.val ≤ 47 ∧ held.val < 256 then .Hold
      else .Flush) := by
  have one : held = 1#usize ↔ held.val = 1 := by
    constructor
    · rintro rfl; decide
    · intro h; exact UScalar.eq_of_val_eq h
  by_cases esc : b = 27#u8 <;> by_cases first : held.val = 1 <;>
    by_cases csi : b = 91#u8 <;> by_cases osc : b = 93#u8 <;>
    by_cases dcs : b = 80#u8 <;> by_cases apc : b = 95#u8 <;>
    by_cases pm : b = 94#u8 <;> by_cases sos : b = 88#u8 <;>
    simp [scanner.escape_byte, scanner.HOLD_CSI, one, esc, first, csi, osc, dcs, apc, pm, sos] <;>
      split_ifs <;> simp_all

theorem string_terminator_exact (kind : U8) (previous : Bool) (b : U8) :
    scanner.string_ends kind previous b = .ok
      (decide (kind = 93#u8 ∧ b = 7#u8) || (previous && decide (b = 92#u8))) := by
  cases previous <;> by_cases k : kind = 93#u8 <;>
    by_cases bel : b = 7#u8 <;> simp [scanner.string_ends, k, bel]

theorem string_hold_exact (kind : U8) (len : Usize) (interesting : Bool) :
    scanner.hold_string kind len interesting =
      .ok (interesting && decide (len.val ≤ (if kind = 95#u8 then 65536 else 16384))) := by
  cases interesting <;> by_cases k : kind = 95#u8 <;>
    simp [scanner.hold_string, scanner.HOLD_STR, scanner.HOLD_APC, k]

theorem admission_exact (validated banned cooling : Bool) (total pressure : Usize)
    (count capForIp : U32) (cap : Usize) :
    admission.decide validated banned cooling total pressure count capForIp cap = .ok (
      if !validated && (banned || decide (pressure ≤ total)) then .Validate
      else if (validated && decide (capForIp ≤ count)) ||
        decide (count = core.num.U32.MAX) || (banned && cooling) then .Busy
      else if cap ≤ total then .Evict else .Check) := by
  cases validated <;> cases banned <;> cases cooling <;>
    (by_cases hp : pressure ≤ total <;> by_cases h : capForIp ≤ count <;>
      by_cases hm : count = core.num.U32.MAX <;> by_cases hc : cap ≤ total <;>
      simp [admission.decide, hp, h, hm, hc])

theorem global_budget_exact (recent : Usize) :
    budget.global_room recent = .ok (decide (recent.val + 1 ≤ 6)) := by
  simp [budget.global_room, budget.PER_MINUTE]

theorem terminal_budget_exact (recent : Usize) :
    budget.terminal_room recent = .ok (decide (recent.val + 1 ≤ 3)) := by
  simp [budget.terminal_room, budget.PER_TERMINAL_MINUTE]

theorem scrollback_clamp_exact (lines : U32) :
    ∃ result, settings.clamp_scrollback lines = .ok result ∧
      result.val = min 100000 (max 500 lines.val) := by
  by_cases lo : lines.val < 500
  · simp [settings.clamp_scrollback, settings.MIN_SCROLLBACK,
      lo, max_eq_left (show lines.val ≤ 500 by omega)]
  · by_cases hi : 100000 < lines.val
    · simp [settings.clamp_scrollback, settings.MIN_SCROLLBACK, settings.MAX_SCROLLBACK,
        lo, hi, max_eq_right (show 500 ≤ lines.val by omega), min_eq_left (show 100000 ≤ lines.val by omega)]
    · simp [settings.clamp_scrollback, settings.MIN_SCROLLBACK, settings.MAX_SCROLLBACK,
        lo, hi, max_eq_right (show 500 ≤ lines.val by omega), min_eq_right (show lines.val ≤ 100000 by omega)]

private theorem le32_roundtrip (x : U32) :
    core.num.U32.from_le_bytes (core.num.U32.to_le_bytes x) = x := by
  cases x with
  | mk bits =>
    have bytes : (↑(core.num.U32.to_le_bytes (UScalar.mk bits)) : List U8) =
        bits.toLEBytes.map (@UScalar.mk .U8) := by
      change (Aeneas.Std.Array.from _ _).val = _
      exact Aeneas.Std.Array.from_val _ _
    apply UScalar.eq_of_val_eq
    change (BitVec.cast (by simp) (BitVec.fromLEBytes (List.map U8.bv
      (core.num.U32.to_le_bytes (UScalar.mk bits)).val))).toNat = bits.toNat
    simp only [BitVec.toNat_cast]
    rw [bytes]
    have map_bytes (l : List Byte) : (l.map (@UScalar.mk .U8)).map U8.bv = l := by
      induction l with
      | nil => rfl
      | cons hd tl ih =>
        change hd :: (tl.map (@UScalar.mk .U8)).map U8.bv = hd :: tl
        rw [ih]
    rw [map_bytes, BitVec.fromLEBytes_toLEBytes (by decide), BitVec.toNat_cast]

private theorem list_four {α : Type} (xs : List α) (h : xs.length = 4) :
    ∃ a b c d, xs = [a, b, c, d] := by
  rcases xs with _ | ⟨a, _ | ⟨b, _ | ⟨c, _ | ⟨d, _ | ⟨e, tail⟩⟩⟩⟩⟩ <;> simp_all

theorem header_roundtrip (channel : U32) (kind : U8) (len : U32) :
    ∃ header, wire_header.encode_header channel kind len = .ok header ∧
      header.val = (core.num.U32.to_le_bytes channel).val ++
        kind :: (core.num.U32.to_le_bytes len).val ∧
      wire_header.header_fields header = .ok (channel, kind, len) := by
  obtain ⟨a, b, c, d, hch⟩ :=
    list_four (core.num.U32.to_le_bytes channel).val (by simp [Array.property])
  obtain ⟨w, x, y, z, hlen⟩ :=
    list_four (core.num.U32.to_le_bytes len).val (by simp [Array.property])
  have chArray : Array.make 4#usize [a, b, c, d] = core.num.U32.to_le_bytes channel := by
    apply Aeneas.Std.Array.ext
    simp [hch]
  have lenArray : Array.make 4#usize [w, x, y, z] = core.num.U32.to_le_bytes len := by
    apply Aeneas.Std.Array.ext
    simp [hlen]
  refine ⟨Array.make 9#usize [a, b, c, d, kind, w, x, y, z], ?_, ?_, ?_⟩
  · simp [wire_header.encode_header, Array.index_usize, hch, hlen, lift]
  · simp [hch, hlen]
  · simp [wire_header.header_fields, Array.index_usize, chArray, lenArray, le32_roundtrip, lift]

end ReginaVerify
