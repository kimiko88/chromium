# UI-AI JavaScript Runtime Bridge

## Runtime model

The JavaScript bridge does not create or maintain a mutable DOM tree. The base scene is the immutable, validated SGBIN document. Runtime state consists of:

- a mutable copy of the signal slots;
- a node-indexed DynamicPatchTable for text, form values, class toggles and supported property overrides;
- the converter's LegacyIdMap and ClassStateMap;
- the latest two-pass LayoutResult and a small set of legacy selector metadata.

Node indices are the preorder indices of the serialized scene. They are shared by the converter maps, the SGBIN node arena, the runtime patches and the layout result. The bridge validates the map indices when RuntimeState is created.

The safe Rust runtime is components/ui_ai_lang/src/js_bridge.rs and has forbid(unsafe_code). The only unsafe-enabled area is the isolated CXX crate at third_party/blink/renderer/core/ui_ai/bridge.rs. V8 integration is in ui_ai_v8_bindings.{h,cc}.

## Initialization and frame scheduling

For a native UI-AI page, create UiAiV8Bindings with CreateNative and pass the canonical UI-AI source. For a converted HTML+CSS page, pass a bounded BDS1 snapshot produced by Blink to CreateLegacy. Both constructors take viewport constraints, a Blink text-measure callback and a frame-invalidation callback.

Install publishes window.__uiaiHost, evaluates legacy_dom_shim.js and installs window.uiai. Native pages receive the uiai API only. Converted pages additionally receive the legacy document/facade proxy.

A conversion with ForceDeopt is not installed as a UI-AI page: Install returns false and the caller must keep Blink's original rendering/event path active. A conversion that only contains Approx diagnostics may be installed under the embedding's explicit quality policy.

The per-Window Oilpan supplement owns the binding and detaches it during LocalDOMWindow disposal. The binding attaches to the current LocalFrameView. Each JS mutation schedules one EnqueueStartOfLifecycleTask. Blink runs that task after WillStartLifecycleUpdate and before its style/layout/paint lifecycle phases. The task calls RuntimeState::commit_microtask_batch once for all queued mutations. If the batch changes geometry, the supplied FrameInvalidationCallback receives LayoutRequired; if it changes only compositor properties, it receives CompositorOnly. The embedding uses that callback to invalidate the relevant UI-AI layer/property state. The callback currently carries a serialized patch batch; the final renderer/compositor consumer still has to apply it to the UI-AI surface.

Text changes require real Blink shaping/line-box metrics. The V8 adapter requests them through TextMeasureCallback before queueing the text mutation. If Blink cannot supply metrics, the setter throws and does not enqueue a partial text update. There is deliberately no character-count/average-width fallback.

## Native JavaScript API

The same API is installed for native and converted pages:

    uiai.signals.get(name)
    uiai.signals.set(name, value)
    uiai.signals.subscribe(name, callback)
    uiai.layout.getBox(id)
    uiai.on(actionOrId, eventType, handler)

Signals preserve their declared bool, f32 or string type. subscribe returns an unsubscribe function; callbacks receive the value after the next committed batch. set is queued and does not synchronously execute layout.

getBox returns the latest committed absolute scene box in CSS pixels, with x, y, w and h. It never forces synchronous layout.

uiai.on matches an event's action first, then its id, then its scene node index (using the @node:<index> key), and finally the wildcard key *. Supported event types are click, input, change, submit, pointerenter, pointerleave and pointermove.

The native node mutation helpers used by the examples are also exposed:

    uiai.nodes.resolve(id)
    uiai.nodes.setText(idOrIndex, text)
    uiai.nodes.setValue(idOrIndex, value)
    uiai.nodes.setProperty(idOrIndex, property, value)
    uiai.nodes.toggleClass(idOrIndex, className, force?)

These helpers write DynamicPatchTable entries; they do not mutate SGBIN.

## Legacy HTML+CSS shim

legacy_dom_shim.js installs the document proxy only when the host sets isLegacyPage. A facade is a JavaScript Proxy carrying one node index. It does not expose a mutable child list or construct DOM elements.

Supported document lookups:

- getElementById(id)
- querySelector("#id")
- querySelector("[name]")
- querySelector("[name=value]")
- querySelector("[data-attribute]")
- querySelector("[data-attribute=value]")

The supported event listeners are click, input, change and submit. Pointer enter/leave/move can also be handled through the UI-AI event API. For converted legacy controls, Blink's native input/change ingress resolves by converted id first, then by a unique `name` attribute. Duplicate `name` values (such as radio groups) are treated as ambiguous and remain on Blink's path unless the control has an id.

Facade properties and operations:

- textContent reads the runtime text payload; writes queue a text patch and ask Blink for fresh text metrics.
- value reads the runtime form-value patch or the converted value attribute; writes queue a form-value patch.
- classList.add/remove/toggle/contains use ClassStateMap signals when the converter emitted a binding. Unknown class toggles are conservatively marked LayoutRequired; they cannot synthesize CSS rules that were not present in the converter snapshot.
- getBoundingClientRect reads the most recently committed LayoutResult.
- style.display, opacity, color/backgroundColor, zIndex, borderRadius and filter map to supported scene properties.
- style.transform accepts only translate(), translateX(), translateY(), scale() and rotate() in px/deg/rad/turn forms. These are lowered to translate_x, translate_y, scale and rotate properties and do not require a layout pass. The independent hit-test transform cache follows those changes, so pointer targeting stays aligned with the compositor result.
- addEventListener/removeEventListener support click, input, change and submit.

The facade preserves id, name, class, value, data-* attributes and the original tag name as immutable scene metadata. Selector queries return a facade for the corresponding node index.

Unsupported operations are intentionally explicit:

- Arbitrary innerHTML/outerHTML mutation is not implemented. It must first be parsed by Blink, resolved against the applicable stylesheets and converted with convert_html_fragment; then the resulting scene patch must be installed as a runtime overlay. The current V8 host does not expose that fragment-reconversion action.
- Full CSS selector grammar, querySelectorAll, traversal through childNodes/children, insert/remove/replace DOM methods, CSSOM stylesheet mutation, inline event-handler attributes and arbitrary custom elements are not emulated.
- The shim does not implement CSS cascade, inheritance or selector matching. Blink remains the source of truth for parsed DOM, computed styles and text shaping.
- classList changes can only update state variants captured in ClassStateMap. New arbitrary selectors require a Blink resnapshot/reconversion.
- Style transforms outside the listed subset, non-pixel transform lengths and CSS color names outside the supported hex format are rejected instead of approximated.

Selectors that the shim cannot represent return null. They do not silently fall back to a real DOM element and create a second mutable API surface.

## Event direction

For an active UI-AI document, Blink's EventHandler forwards real mouse/touch coordinates to UiAiDocumentRuntime. The legacy DOM hit-test/dispatch path is suppressed for that surface. RuntimeState hit-tests the committed LayoutResult, orders overlapping hits by z-index/depth, resolves the nearest ancestor action wrapper and appends the serialized event. Mouse leave and target transitions generate pointerleave/pointerenter. The event batch is sent to registered JavaScript callbacks after the next lifecycle commit.

Blink's HTMLInputElement/HTMLTextAreaElement/TextControlElement hooks forward user-edited values by converted id or unique `name` into DispatchInputEvent/DispatchChangeEvent. HTMLFormElement routes a converted form by id or unique `name` in PrepareForSubmission and queues DispatchSubmit instead of performing a second native navigation. The submit handler is delivered at the next lifecycle commit; the shim does not emulate a synchronous cancelable DOM SubmitEvent or native default-prevention/navigation semantics. Controls/forms without a mapped id or unique name stay on Blink's legacy path.

Compositor transforms use a separate preorder affine cache for hit-testing. Translate/rotate/scale mutations (including signal-bound transforms) update that cache without touching LayoutResult or layout_generation; pointer coordinates are inverse-transformed before testing each node's committed layout box.

Converted buttons need an explicit action: use data-action or data-on-click. data-on-click is lowered to a transparent Interact wrapper and is also accepted as the button's action binding. A form must carry an explicit action attribute (action="" is valid); otherwise the browser's implicit current-document URL is not guessed and the converter marks the subtree ForceDeopt.

ForceDeopt pages never install the UI-AI runtime, so their normal Blink input/event path remains active. Input/accessibility/selection behavior for a fully native UI-AI surface still requires the separate renderer/accessibility integration described by the broader browser architecture.

## Examples

- examples/native_page.js: signal reads/writes/subscriptions, node text patches, action handlers and box queries.
- examples/converted_legacy_page.js: id/name/data-* selectors, click/input/submit listeners, textContent, style and classList facades.

## Tests and verification

js_bridge.rs includes unit tests for pointer hit testing, transform-aware hit testing without a layout pass, action dispatch through Interact wrappers, compositor/layout dirty classification, single-layout microtask batching, transaction rollback, class-state geometry/compositor toggles, text metric failure/retry, pointerenter/leave transitions, unique-name selector resolution, input/submit JSON serialization and display:none hit-test behavior.

These tests and the CXX/Chromium integration have not been compiled or run in a configured Chromium output directory in this task. The GN targets, generated CXX header, Oilpan frame lifecycle and V8 binding signatures must be built and tested in the fork before treating this branch as production-ready.
