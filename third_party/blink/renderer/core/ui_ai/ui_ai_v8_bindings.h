// Copyright 2026
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#ifndef THIRD_PARTY_BLINK_RENDERER_CORE_UI_AI_UI_AI_V8_BINDINGS_H_
#define THIRD_PARTY_BLINK_RENDERER_CORE_UI_AI_UI_AI_V8_BINDINGS_H_

#include <array>
#include <cstdint>
#include <memory>
#include <optional>
#include <string>
#include <vector>

#include "base/containers/span.h"
#include "base/functional/callback.h"
#include "base/memory/weak_ptr.h"
#include "components/autofill/core/common/form_data.h"
#include "third_party/blink/renderer/platform/heap/persistent.h"
#include "third_party/blink/renderer/core/core_export.h"
#include "third_party/blink/renderer/platform/wtf/text/wtf_string.h"
#include "third_party/blink/renderer/core/ui_ai/bridge.rs.h"
#include "ui/gfx/geometry/size_f.h"
#include "ui/accessibility/ax_tree_update.h"
#include "url/gurl.h"
#include "v8/include/v8.h"

namespace blink {

class LocalFrameView;
class ScriptState;

struct UiAiPaintFrame {
  std::vector<uint8_t> op_bytes;
  std::vector<uint8_t> data;
  uint32_t record_size = 0;
  float content_width = 0.0f;
  float content_height = 0.0f;
  uint64_t generation = 0;
};

struct UiAiOverlayPaint {
  std::vector<uint8_t> op_bytes;
  std::vector<uint8_t> data;
  uint32_t record_size = 0;
};

// Installs window.__uiaiHost into one V8 context and owns its opaque Rust
// RuntimeState. Install() attaches the binding to the current LocalFrameView
// and schedules each batch before the next layout/paint lifecycle.
class CORE_EXPORT UiAiV8Bindings final {
 public:
  using TextMeasureCallback =
      base::RepeatingCallback<std::optional<gfx::SizeF>(uint32_t, const String&)>;
  using FrameInvalidationCallback =
      base::RepeatingCallback<void(uint8_t dirty_flag,
                                   uint64_t layout_generation,
                                   const String& scene_updates_json)>;

  static std::unique_ptr<UiAiV8Bindings> CreateNative(
      ScriptState*,
      const std::string& canonical_source,
      float viewport_width,
      float viewport_height,
      TextMeasureCallback,
      FrameInvalidationCallback);

  static std::unique_ptr<UiAiV8Bindings> CreateLegacy(
      ScriptState*,
      base::span<const uint8_t> blink_snapshot,
      float viewport_width,
      float viewport_height,
      TextMeasureCallback,
      FrameInvalidationCallback);

  ~UiAiV8Bindings();

  UiAiV8Bindings(const UiAiV8Bindings&) = delete;
  UiAiV8Bindings& operator=(const UiAiV8Bindings&) = delete;

  // Publishes window.__uiaiHost and evaluates the packaged shim source.
  bool Install(const String& legacy_dom_shim_source);

  // Attach to the frame's lifecycle start hook. CommitBeforeFrame is enqueued
  // once and runs after WillStartLifecycleUpdate but before layout/paint.
  void AttachToFrameView(LocalFrameView&);
  void DetachFromFrameView();

  // Can also be called directly by a custom renderer pre-frame hook.
  bool CommitBeforeFrame();

  // Blink event ingress. Coordinates are CSS pixels in the scene viewport.
  void DispatchPointerEvent(float x, float y, const char* kind);
  void DispatchInputEvent(uint32_t node_idx, const String& value);
  void DispatchChangeEvent(uint32_t node_idx, const String& value);
  void DispatchSubmit(uint32_t node_idx);
  bool ValidateAutofillTargets(base::span<const uint32_t> node_indices) const;
  bool ApplyAutofillValues(base::span<const uint32_t> node_indices,
                           base::span<const String> values);

  bool RequiresBlinkFallback() const;
  bool UpdateViewportConstraints(float width, float height);
  uint64_t PaintGeneration() const;
  std::optional<UiAiPaintFrame> BuildPaintFrame() const;
  // Native browser projections exported from the committed effective scene.
  std::optional<std::string> BuildAXTreeUpdateJson() const;
  std::optional<std::string> FindTextMatchesJson(
      const String& query,
      bool case_sensitive) const;
  String CopySelectedText(float start_x,
                          float start_y,
                          float end_x,
                          float end_y) const;
  std::optional<std::string> ExtractTranslatableUnitsJson() const;
  bool QueueTranslations(base::span<const uint32_t> node_indices,
                          base::span<const String> translated_text);
  std::optional<std::string> BuildAutofillFormsJson() const;
  std::optional<ui_ai::RuntimeCdpResult> HandleCdpCommand(
      const std::string& method,
      const std::string& params_json);
  std::optional<UiAiOverlayPaint> BuildSelectionPaint(
      float start_x,
      float start_y,
      float end_x,
      float end_y,
      uint32_t rgba_color) const;
  std::optional<ui::AXTreeUpdate> BuildAXTreeUpdate() const;
  std::optional<std::vector<autofill::FormData>> BuildAutofillForms(
      const GURL& document_url) const;
  std::optional<uint32_t> ResolveNodeId(const String& id) const;
  std::array<uint32_t, 3> ReadSharedFlags() const;
  void ClearDeoptFlag();
  std::optional<uint32_t> ResolveNodeByAttribute(const String& name,
                                                 const String& value) const;

 private:
  UiAiV8Bindings(ScriptState*,
                 rust::Box<ui_ai::UiAiRuntime>,
                 bool is_legacy_page,
                 TextMeasureCallback,
                 FrameInvalidationCallback);

  static UiAiV8Bindings* FromCallback(
      const v8::FunctionCallbackInfo<v8::Value>&);

  static void SignalGetCallback(const v8::FunctionCallbackInfo<v8::Value>&);
  static void SignalSetCallback(const v8::FunctionCallbackInfo<v8::Value>&);
  static void GetBoxCallback(const v8::FunctionCallbackInfo<v8::Value>&);
  static void ResolveIdCallback(const v8::FunctionCallbackInfo<v8::Value>&);
  static void QueryAttributeCallback(const v8::FunctionCallbackInfo<v8::Value>&);
  static void GetNodeInfoCallback(const v8::FunctionCallbackInfo<v8::Value>&);
  static void GetTextCallback(const v8::FunctionCallbackInfo<v8::Value>&);
  static void GetValueCallback(const v8::FunctionCallbackInfo<v8::Value>&);
  static void GetAttributeCallback(const v8::FunctionCallbackInfo<v8::Value>&);
  static void GetPropertyCallback(const v8::FunctionCallbackInfo<v8::Value>&);
  static void HasClassCallback(const v8::FunctionCallbackInfo<v8::Value>&);
  static void QueueTextCallback(const v8::FunctionCallbackInfo<v8::Value>&);
  static void QueueValueCallback(const v8::FunctionCallbackInfo<v8::Value>&);
  static void QueuePropertyCallback(const v8::FunctionCallbackInfo<v8::Value>&);
  static void ToggleClassCallback(const v8::FunctionCallbackInfo<v8::Value>&);
  static void SetEventBatchCallback(const v8::FunctionCallbackInfo<v8::Value>&);
  static void ScheduleCommitCallback(const v8::FunctionCallbackInfo<v8::Value>&);
  static void DispatchClickCallback(const v8::FunctionCallbackInfo<v8::Value>&);

  bool AddHostFunction(const char* name, v8::FunctionCallback);
  void ThrowException(const std::string& message) const;
  std::string ToUtf8(v8::Local<v8::Value>) const;
  v8::Local<v8::Value> ParseJson(const std::string&) const;
  void SetReturnJson(const v8::FunctionCallbackInfo<v8::Value>&,
                     const std::string&) const;
  std::string CapturePreservedStateJson(const std::string& reason) const;
  void QueueText(uint32_t node_idx, const String& value);
  void QueueInput(uint32_t node_idx, const String& value, bool change);
  void ScheduleFrameCommit();
  void RunScheduledCommit();

  ScriptState* script_state_;
  rust::Box<ui_ai::UiAiRuntime> runtime_;
  TextMeasureCallback text_measure_;
  FrameInvalidationCallback frame_invalidation_;
  v8::Global<v8::Object> host_object_;
  v8::Global<v8::Function> event_batch_callback_;
  v8::Global<v8::ArrayBuffer> shared_flags_buffer_;
  bool is_legacy_page_ = false;
  bool commit_scheduled_ = false;
  bool frame_commit_task_enqueued_ = false;
  bool deopt_requested_ = false;
  WeakPersistent<LocalFrameView> frame_view_;
  base::WeakPtrFactory<UiAiV8Bindings> weak_factory_{this};
};

}  // namespace blink

#endif  // THIRD_PARTY_BLINK_RENDERER_CORE_UI_AI_UI_AI_V8_BINDINGS_H_
