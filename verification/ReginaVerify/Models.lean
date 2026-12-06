import ReginaVerify.Extracted

open Aeneas.Std

namespace ReginaVerify.Model

/- The decoder's byte buffer is represented by its length and cursor.
   An append, compaction, or successful read is one transition. -/
inductive DecoderStep : (Nat × Nat) → (Nat × Nat) → Prop
  | append (size cursor received : Nat) :
      DecoderStep (size, cursor) (size + received, cursor)
  | compact (size cursor : Nat) :
      DecoderStep (size, cursor) (size - cursor, 0)
  | read (size cursor payload : Nat) (fits : cursor + (9 + payload) ≤ size) :
      DecoderStep (size, cursor) (size, cursor + (9 + payload))

theorem decoder_cursor (step : DecoderStep before after) (valid : before.2 ≤ before.1) :
    after.2 ≤ after.1 := by
  cases step <;> simp_all; omega

theorem field_slice_in_bounds (size offset width endPos : Nat)
    (endpoint : endPos = offset + width) (fits : endPos ≤ size) :
    offset ≤ endPos ∧ endPos ≤ size ∧ endPos - offset = width := by omega

/- Counts for one bucket and one transport under the same lock. Eviction or
   release removes a live ticket. A removal may also be from this bucket. -/
inductive SlotStep (cap capForIp : Nat) : (Nat × Nat) → (Nat × Nat) → Prop
  | check (total count : Nat) (room : total < cap) (sourceRoom : count < capForIp) :
      SlotStep cap capForIp (total, count) (total + 1, count + 1)
  | evict (total count removed : Nat) (live : 0 < total)
      (sourceRoom : count < capForIp) (sameSource : removed ≤ 1) (tracked : removed ≤ count) :
      SlotStep cap capForIp (total, count) (total, count - removed + 1)
  | free (total count removed : Nat) (sameSource : removed ≤ 1) (tracked : removed ≤ count) :
      SlotStep cap capForIp (total, count) (total - 1, count - removed)

theorem admission_caps (step : SlotStep cap capForIp before after)
    (totalBound : before.1 ≤ cap) (bucketBound : before.2 ≤ capForIp) :
    after.1 ≤ cap ∧ after.2 ≤ capForIp := by
  cases step <;> simp_all <;> omega

/- A held scanner prefix is either an ESC/CSI or a string. A completed
   sequence is emitted immediately, so only retained lengths enter this model. -/
inductive Buffer
  | empty
  | escape (len : Nat)
  | string (apc : Bool) (len : Nat)

def Buffer.valid : Buffer → Prop
  | .empty => True
  | .escape len => 1 ≤ len ∧ len ≤ 256
  | .string apc len => 2 ≤ len ∧ len ≤ if apc then 65536 else 16384

inductive ScanStep : Buffer → Buffer → Prop
  | restart (old) : ScanStep old (.escape 1)
  | introduce (apc) : ScanStep (.escape 1) (.string apc 2)
  | extendEscape (len) (room : len < 256) : ScanStep (.escape len) (.escape (len + 1))
  | extendString (apc len) (room : len < if apc then 65536 else 16384) :
      ScanStep (.string apc len) (.string apc (len + 1))
  | flush (old) : ScanStep old .empty

theorem scanner_buffer (step : ScanStep before after) (valid : before.valid) :
    after.valid := by
  cases step <;> simp_all [Buffer.valid] <;> first | omega | split <;> omega

/- Time is represented in integral milliseconds. A list models successful
   notifications only. Filtering expresses the rolling window contents
   after the production deque has popped its expired prefix. -/
def recent (now : Nat) (history : List (Nat × Nat)) :=
  history.filter fun event => now - event.1 < 60000

def forTerminal (terminal : Nat) (history : List (Nat × Nat)) :=
  history.filter fun event => event.2 == terminal

def budgetAfter (now terminal : Nat) (history : List (Nat × Nat)) :=
  let window := recent now history
  if window.length < 6 ∧ (forTerminal terminal window).length < 3 then
    (now, terminal) :: window
  else window

theorem notification_window (now terminal : Nat) (history : List (Nat × Nat))
    (globalBound : (recent now history).length ≤ 6)
    (terminalBound : ∀ t, (forTerminal t (recent now history)).length ≤ 3) :
    (budgetAfter now terminal history).length ≤ 6 ∧
      ∀ t, (forTerminal t (budgetAfter now terminal history)).length ≤ 3 := by
  by_cases room : (recent now history).length < 6 ∧
      (forTerminal terminal (recent now history)).length < 3
  · simp only [budgetAfter, room]
    constructor
    · simp; omega
    · intro t
      by_cases same : terminal = t
      · subst t
        simpa [forTerminal] using room.2
      · simpa [forTerminal, same] using terminalBound t
  · simpa only [budgetAfter, room, ite_false] using And.intro globalBound terminalBound

def maySend (now : Nat) (globalLast terminalLast : Option Nat) : Bool :=
  globalLast.all (fun last => 1000 ≤ now - last) &&
    terminalLast.all (fun last => 5000 ≤ now - last)

theorem notification_spacing (now : Nat) (globalLast terminalLast : Option Nat)
    (allowed : maySend now globalLast terminalLast = true) :
    (∀ last ∈ globalLast, last + 1000 ≤ now) ∧
      (∀ last ∈ terminalLast, last + 5000 ≤ now) := by
  cases globalLast <;> cases terminalLast <;> simp_all [maySend, Option.all] <;> omega


/- A decoder may discard the already-consumed prefix before appending each
   chunk. Each flag describes that wrapper decision, which differs by codec. -/
def appendChunk (state : List U8 × Nat) (chunk : Bool × List U8) : List U8 × Nat :=
  if chunk.1 then (state.1.drop state.2 ++ chunk.2, 0)
  else (state.1 ++ chunk.2, state.2)

private theorem appendChunk_unread (state : List U8 × Nat) (chunk : Bool × List U8)
    (valid : state.2 ≤ state.1.length) :
    let next := appendChunk state chunk
    next.2 ≤ next.1.length ∧ next.1.drop next.2 = state.1.drop state.2 ++ chunk.2 := by
  cases chunk with
  | mk compact bytes =>
    cases compact <;> simp [appendChunk, List.drop_append_of_le_length valid]
    omega

theorem decoder_chunks (chunks : List (Bool × List U8)) (state : List U8 × Nat)
    (valid : state.2 ≤ state.1.length) :
    let result := chunks.foldl appendChunk state
    result.2 ≤ result.1.length ∧
      result.1.drop result.2 = state.1.drop state.2 ++ chunks.flatMap Prod.snd := by
  induction chunks generalizing state with
  | nil => simpa
  | cons chunk chunks ih =>
    obtain ⟨stepValid, stepBytes⟩ := appendChunk_unread state chunk valid
    obtain ⟨endValid, endBytes⟩ := ih (appendChunk state chunk) stepValid
    exact ⟨endValid, by simpa [List.foldl_cons, List.flatMap_cons, stepBytes, List.append_assoc]
      using endBytes⟩
end ReginaVerify.Model
