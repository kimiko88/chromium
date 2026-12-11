# SPEC_UIAI — AI-native scene graph, type system and SGBIN

This file is the normative contract for the Rust crate in this directory.

## 1. Architecture

- No global CSS cascade, selector specificity or implicit inheritance in the
  compiled scene graph. Blink resolves legacy CSS once before export.
- A single border-box model. External margins are lowered into parent gap,
  parent alignment / spacers, or explicit local padding wrappers. No margin
  property is serialized.
- Deterministic two-pass layout: constraints flow down; measured sizes flow up.
  The layout adapter uses explicit intrinsic measurements supplied by Blink.
- layer, transform, clip and effect are layout-transparent compositor wrappers.
  Their mutation must be classified as compositor-only.
- #![forbid(unsafe_code)] is mandatory in the core Rust crate. CXX FFI lives
  in a separate Blink-only boundary crate; the core reads &[u8] and contains
  no unsafe code or mmap implementation.
- No mock, placeholder or silent fallback is permitted. Every unsupported or
  approximated input construct produces a ConversionIssue.

## 2. Canonical source grammar

Document order:

1. state and anim declarations.
2. Optional theme { color.*, radius.*, space.*, size.*, shadow.*, num.* }.
3. Zero or more trait declarations, including conditional property blocks.
4. Exactly one root container.

Containers: row(...) {}, col(...) {}, flex(dir: row|col, ...) {},
grid(cols: N|[tracks], rows: ..., gap: len|[r,c]) {},
stack(align: ...) {}, pin(anchor: ..., offset: [dx,dy]) {},
box(...) {}, form(action: ..., method: get|post, ...) {}.

Compositor and interaction wrappers: layer, transform, clip, effect,
interact. Content nodes: text, prose, rich, btn, input, img,
vector / path, and spacer.

Properties are statically typed. Axes use pack (start, center, end, between,
around, evenly) and align (start, center, end, stretch, baseline). Dimensions
use len | fill | fit | auto; spacing uses pad, gap and spacer. opacity is
finite and in [0,1]. IDs are unique in the AST.

Traits merge left-to-right (t1 ⊕ t2 ⊕ local). Responsive and interaction
overrides are co-located (@sm, @md, @lg, @xl, @dark, @hover, @focus,
@active, @disabled, @invalid, @checked). Signal references use $name.

## 3. SGBIN v1.0

Little-endian, all section starts aligned to 8 bytes.

### Header (32 bytes)

| Offset | Field | Type |
|---:|---|---|
| 0x00 | magic SGB1 | 4 bytes |
| 0x04 | major version 1 | u16 |
| 0x06 | minor version 0 | u16 |
| 0x08 | flags | u32 |
| 0x0C | root node offset | u32 |
| 0x10 | string pool offset | u32 |
| 0x14 | signal table offset | u32 |
| 0x18 | property table offset | u32 |
| 0x1C | total byte length | u32 |

### StringPool

count:u32, reserved:u32, followed by count pairs rel_off:u32, len:u32,
followed by contiguous UTF-8 bytes. rel_off is relative to the beginning of
StringPool. String indices are stable for a single compilation and duplicate
strings are interned.

### SignalTable (32-byte records)

sig_kind:u8, ease_fn:u8, pad:u16, source_sig:u32, param_a:f32,
param_b:f32, param_c:f32, current_val:f32, reserved:u64.
current_val is at record offset +0x14.

### PropTable (16-byte records)

prop_key:u16, val_tag:u16, binding_mode:u32, payload:[u8;8].
Tags: 1=F32, 4=RGBA, 5=DimPair, 7=TokenRef, 8=StringRef.
Binding modes: 0=literal, 1=signal, 2=theme token.

### NodeArena (32-byte preorder records)

kind:u16, flags:u16, prop_start:u32, prop_count:u16, pad:u16,
child_count:u32, subtree_bytes:u32, payload_str_idx:u32,
signal_bind_idx:u32, reserved:u32. subtree_bytes includes the node's 32-byte
record and every record in its subtree, allowing constant-time subtree skips.
All offsets and lengths are validated before a view is exposed.

## 4. Chromium integration boundary

Blink owns HTML5 tree construction, external stylesheet fetching, CSS parsing,
selector matching, cascade layers, media queries, Shadow DOM scoping and
computed-style resolution. The adapter exports a BlinkPageSnapshot containing
the DOM nodes, computed values, matched declarations (with origin, importance,
specificity and source order), pseudo-state matches, source IDs and intrinsic
measurements. The Rust converter never implements a competing HTML or CSS
parser and never fetches resources itself.

The converter must either preserve a construct in the scene graph or add a
reported issue with selector / node identity, severity (Info, Approx,
ForceDeopt) and reason. ForceDeopt means the caller must retain legacy Blink
rendering for the affected subtree or document.

The HTML/CSS bridge returns ConvertedPage with the resolved AST, canonical
source, SGBIN bytes, legacy ID map, class-state bindings, report and deopt
score. Fragment conversion consumes a fragment already parsed and styled by
Blink, with an inherited conversion context and stylesheet index.

## 5. Hybrid scene

The base SGBIN view is immutable and borrows its original byte slice. Runtime
nodes live in a safe generational slot map. Patches address base node indices
and may replace a node, hide it, or supply an explicit ordered child vector.
Overlay IDs include a generation; stale IDs are errors, never silently
reinterpreted. Mutations change overlay metadata only and never rewrite SGBIN.
The combined tree is validated and traversed iteratively; cycles, repeated
parents and stale references are rejected before layout.

## 6. Required verification

Unit tests cover cascade priority (important, specificity and source order),
margin lowering (gap, alignment / spacer and padding wrapper), state signal
extraction, and ForceDeopt cases including floats, Shadow DOM and excluded
CSS constructs. Hybrid tests cover generation invalidation, replace / hide /
ordered child patches, stale references, cycles and deterministic nested
layout. Integration tests must use Blink-produced snapshots and compare the
result against legacy Blink geometry and state transitions.


## 7. Chromium implementation profile and integration status

### UI-AI parser and checker

\`src/parser.rs\` implements a bounded LL(1) lexer/parser and a static checker
for the supported canonical grammar. It parses state and animation
declarations, themes, traits, local properties, nodes and conditional blocks.
Trait properties merge left-to-right, with local values taking precedence.
Unknown properties, malformed tuple values, duplicate IDs and invalid typed
values are errors.

The current frontend parses the state conditions \`@sm\`, \`@md\`, \`@lg\`,
\`@xl\`, \`@dark\`, \`@hover\`, \`@focus\`, \`@active\`, \`@disabled\`,
\`@invalid\` and \`@checked\`. It represents each condition with a boolean
signal. A viewport/color-scheme environment provider and DOM event dispatcher
must still update those signals at runtime; the parser does not claim that
those platform events are connected.

The supported typed extensions include grid column/row definitions, a
two-component \`offset\` for pins, a two-component \`view\` pair, \`spacer(min:)\`,
blend modes and explicit \`on_click\` / \`on_hover\` action bindings. The layout
engine supports equal \`1fr\` tracks; unsupported track functions return
\`UnsupportedGridTracks\`.

### Blink BDS1 snapshot bridge

The Blink-side producer is
\`third_party/blink/renderer/core/ui_ai/blink_scene_snapshot_builder.cc\`.
It updates Blink style/layout on the owning sequence, walks the real DOM,
reads computed style through Blink's CSS style declaration API and writes a
bounded BDS1 record stream. It does not parse source HTML/CSS or implement a
second selector engine.

BDS1 has a 20-byte header:

| Offset | Field | Type |
|---:|---|---|
| \`0x00\` | magic \`BDS1\` | 4 bytes |
| \`0x04\` | major \`1\` | u16 |
| \`0x06\` | minor \`0\` | u16 |
| \`0x08\` | total byte length | u32 |
| \`0x0C\` | node count | u32 |
| \`0x10\` | flags | u32 |

Flag bit 0 means the snapshot contains computed-style winners only. Each
recursive node record contains type/flags, attribute/declaration/child counts,
UTF-8 length-prefixed tag and text, optional intrinsic box dimensions, then
attribute pairs, computed property/value pairs and child records. The Rust
reader enforces depth, node, string and total-buffer bounds.

The current producer sets the computed-style-only flag. This is deliberate:
it does not yet export matched selector candidates, cascade origin/importance/
layer/specificity, pseudo-state variants or class-state variants. The Rust
converter therefore records \`ForceDeopt\` for this snapshot, and the caller
must retain Blink rendering. Text nodes also receive \`ForceDeopt\` until
shaping runs, bidi, font fallback and line-break data are exported.

### FFI boundary

\`third_party/blink/renderer/core/ui_ai/bridge.rs\` is the only Rust file in
this integration with an unsafe allowance. It is built as
\`ui_ai_blink_ffi\`; \`ui_ai_lang\` remains \`#![forbid(unsafe_code)]\`. The Blink
entry point \`ConvertDocumentToUiAi(Document&)\` returns status, deopt score,
SGBIN and diagnostics. Status 0 means no ForceDeopt issue, 1 means conversion
was produced but Blink fallback is required, and 2 means snapshot/conversion
failure.

The entry point is an export/diagnostic bridge, not a renderer switch. It is
not yet called by Blink's paint/compositing pipeline. In particular, it does
not replace LayoutNG, paint property trees, hit testing, accessibility,
selection, event dispatch or the compositor.

### Runtime invalidation classes

\`HybridScene\` reports \`SceneInvalidation::CompositorOnly\` when an overlay or
signal update changes only opacity, z, transform, clip, radius, shadow or
backdrop effect properties. Size, text/payload, structural and other
layout-affecting changes report \`Layout\`. Structural patch changes always
report \`Layout\`. These classifications are available to the future
compositor/renderer adapter; they do not themselves schedule a Chromium
compositor frame.

### Verification status

Rust unit tests are included in the GN target with
\`build_native_rust_unit_tests = true\`. This branch has not been built with
\`gn gen\` / \`autoninja\` in a configured Chromium checkout during this change.
The C++ Blink bridge, generated CXX bindings and Rust test target must pass
the normal Chromium build before the draft can be considered verified.
