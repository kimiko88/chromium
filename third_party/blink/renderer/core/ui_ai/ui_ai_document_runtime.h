// Copyright 2026
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#ifndef THIRD_PARTY_BLINK_RENDERER_CORE_UI_AI_UI_AI_DOCUMENT_RUNTIME_H_
#define THIRD_PARTY_BLINK_RENDERER_CORE_UI_AI_UI_AI_DOCUMENT_RUNTIME_H_

#include <array>
#include <memory>
#include <optional>
#include <string>

#include "base/containers/span.h"
#include "third_party/blink/renderer/core/core_export.h"
#include "third_party/blink/renderer/core/ui_ai/ui_ai_v8_bindings.h"
#include "third_party/blink/renderer/platform/heap/garbage_collected.h"
#include "third_party/blink/renderer/platform/supplementable.h"
#include "third_party/blink/renderer/platform/wtf/text/wtf_string.h"

namespace blink {

class LocalDOMWindow;
class ScriptState;

// Per-Window owner for the opaque Rust scene/runtime. The Oilpan supplement
// owns the non-GC CXX wrapper and explicitly detaches it in a pre-finalizer.
class CORE_EXPORT UiAiDocumentRuntime final
    : public GarbageCollected<UiAiDocumentRuntime>,
      public Supplement<LocalDOMWindow> {
  USING_PRE_FINALIZER(UiAiDocumentRuntime, Dispose);

 public:
  static const char kSupplementName[];

  static UiAiDocumentRuntime& From(LocalDOMWindow&);
  static UiAiDocumentRuntime* FromIfExists(LocalDOMWindow&);

  static bool InstallNative(
      ScriptState*,
      const std::string& canonical_source,
      const String& legacy_dom_shim_source,
      float viewport_width,
      float viewport_height,
      UiAiV8Bindings::TextMeasureCallback,
      UiAiV8Bindings::FrameInvalidationCallback);

  static bool InstallLegacy(
      ScriptState*,
      base::span<const uint8_t> blink_snapshot,
      const String& legacy_dom_shim_source,
      float viewport_width,
      float viewport_height,
      UiAiV8Bindings::TextMeasureCallback,
      UiAiV8Bindings::FrameInvalidationCallback);

  bool IsActive() const;
  bool RequiresBlinkFallback() const;
  bool UpdateViewportConstraints(float width, float height);
  uint64_t PaintGeneration() const;
  std::optional<UiAiPaintFrame> BuildPaintFrame() const;
  std::array<uint32_t, 3> ReadSharedFlags() const;
  void ClearDeoptFlag();

  void DispatchPointerEvent(float x, float y, const char* kind);
  void DispatchInputEvent(uint32_t node_idx, const String& value);
  void DispatchChangeEvent(uint32_t node_idx, const String& value);
  void DispatchSubmit(uint32_t node_idx);
  bool DispatchInputForLegacyControl(const String& id,
                                     const String& name,
                                     const String& value);
  bool DispatchChangeForLegacyControl(const String& id,
                                      const String& name,
                                      const String& value);
  bool DispatchSubmitForLegacyForm(const String& id, const String& name);

  std::optional<uint32_t> ResolveNodeId(const String& id) const;

  void Dispose();
  void Trace(Visitor* visitor) const override;

  // Public for MakeGarbageCollected; construction is still restricted to
  // the supplement's static From() factory by normal call-site discipline.
  explicit UiAiDocumentRuntime(LocalDOMWindow& window)
      : Supplement<LocalDOMWindow>(window) {}

 private:
  bool Install(std::unique_ptr<UiAiV8Bindings>,
               const String& legacy_dom_shim_source);

  std::unique_ptr<UiAiV8Bindings> bindings_;
};

}  // namespace blink

#endif  // THIRD_PARTY_BLINK_RENDERER_CORE_UI_AI_UI_AI_DOCUMENT_RUNTIME_H_
