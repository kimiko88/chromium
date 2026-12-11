// Copyright 2026
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "third_party/blink/renderer/core/ui_ai/ui_ai_document_runtime.h"

#include <limits>
#include <utility>
#include "base/strings/utf_string_conversions.h"

#include "third_party/blink/renderer/core/frame/local_dom_window.h"
#include "third_party/uiai_engine/uiai_projection_adapter.h"
#include "third_party/blink/renderer/platform/bindings/script_state.h"

namespace blink {

const char UiAiDocumentRuntime::kSupplementName[] = "UiAiDocumentRuntime";

// static
UiAiDocumentRuntime& UiAiDocumentRuntime::From(LocalDOMWindow& window) {
  UiAiDocumentRuntime* supplement =
      Supplement<LocalDOMWindow>::From<UiAiDocumentRuntime>(window);
  if (!supplement) {
    supplement = MakeGarbageCollected<UiAiDocumentRuntime>(window);
    ProvideTo(window, supplement);
  }
  return *supplement;
}

// static
UiAiDocumentRuntime* UiAiDocumentRuntime::FromIfExists(
    LocalDOMWindow& window) {
  return Supplement<LocalDOMWindow>::From<UiAiDocumentRuntime>(window);
}

// static
bool UiAiDocumentRuntime::InstallNative(
    ScriptState* script_state,
    const std::string& canonical_source,
    const String& legacy_dom_shim_source,
    float viewport_width,
    float viewport_height,
    UiAiV8Bindings::TextMeasureCallback text_measure,
    UiAiV8Bindings::FrameInvalidationCallback frame_invalidation) {
  if (!script_state)
    return false;
  LocalDOMWindow* window = LocalDOMWindow::From(script_state);
  if (!window)
    return false;

  auto binding = UiAiV8Bindings::CreateNative(
      script_state, canonical_source, viewport_width, viewport_height,
      std::move(text_measure), std::move(frame_invalidation));
  return From(*window).Install(std::move(binding), legacy_dom_shim_source);
}

// static
bool UiAiDocumentRuntime::InstallLegacy(
    ScriptState* script_state,
    base::span<const uint8_t> blink_snapshot,
    const String& legacy_dom_shim_source,
    float viewport_width,
    float viewport_height,
    UiAiV8Bindings::TextMeasureCallback text_measure,
    UiAiV8Bindings::FrameInvalidationCallback frame_invalidation) {
  if (!script_state)
    return false;
  LocalDOMWindow* window = LocalDOMWindow::From(script_state);
  if (!window)
    return false;

  auto binding = UiAiV8Bindings::CreateLegacy(
      script_state, blink_snapshot, viewport_width, viewport_height,
      std::move(text_measure), std::move(frame_invalidation));
  if (binding->RequiresBlinkFallback())
    return false;
  return From(*window).Install(std::move(binding), legacy_dom_shim_source);
}

bool UiAiDocumentRuntime::Install(
    std::unique_ptr<UiAiV8Bindings> bindings,
    const String& legacy_dom_shim_source) {
  Dispose();
  if (!bindings)
    return false;

  // Validate the effective initial scene before exposing a host object or
  // executing the legacy shim. A paint miss here must be a side-effect-free
  // Blink fallback: unsupported controls, images, borders, effects or
  // malformed PaintOps must never leave a facade installed over a Blink page.
  if (!bindings->BuildPaintFrame())
    return false;

  if (!bindings->Install(legacy_dom_shim_source))
    return false;
  bindings_ = std::move(bindings);
  return true;
}

bool UiAiDocumentRuntime::IsActive() const {
  return bindings_ && !bindings_->RequiresBlinkFallback();
}

bool UiAiDocumentRuntime::RequiresBlinkFallback() const {
  return !bindings_ || bindings_->RequiresBlinkFallback();
}

bool UiAiDocumentRuntime::UpdateViewportConstraints(float width, float height) {
  return bindings_ && bindings_->UpdateViewportConstraints(width, height);
}

uint64_t UiAiDocumentRuntime::PaintGeneration() const {
  return bindings_ ? bindings_->PaintGeneration() : 0;
}

std::optional<UiAiPaintFrame> UiAiDocumentRuntime::BuildPaintFrame() const {
  if (!IsActive())
    return std::nullopt;
  return bindings_->BuildPaintFrame();
}

bool UiAiDocumentRuntime::BuildAXTreeUpdate(
    ui::AXTreeUpdate* update) const {
  if (!IsActive() || !update)
    return false;
  std::optional<std::string> json = bindings_->BuildAXTreeUpdateJson();
  return json && uiai::BuildAXTreeUpdateFromJson(*json, update);
}

bool UiAiDocumentRuntime::BuildAutofillForms(
    const GURL& document_url,
    std::vector<autofill::FormData>* forms) const {
  if (!IsActive() || !forms)
    return false;
  std::optional<std::string> json = bindings_->BuildAutofillFormsJson();
  return json &&
         uiai::BuildAutofillFormsFromJson(*json, document_url, forms);
}

std::optional<std::string> UiAiDocumentRuntime::FindTextMatchesJson(
    const String& query,
    bool case_sensitive) const {
  if (!IsActive())
    return std::nullopt;
  return bindings_->FindTextMatchesJson(query, case_sensitive);
}

String UiAiDocumentRuntime::CopySelectedText(float start_x,
                                             float start_y,
                                             float end_x,
                                             float end_y) const {
  if (!IsActive())
    return String();
  return bindings_->CopySelectedText(start_x, start_y, end_x, end_y);
}

std::optional<std::string>
UiAiDocumentRuntime::ExtractTranslatableUnitsJson() const {
  if (!IsActive())
    return std::nullopt;
  return bindings_->ExtractTranslatableUnitsJson();
}

bool UiAiDocumentRuntime::QueueTranslations(
    base::span<const uint32_t> node_indices,
    base::span<const String> translated_text) {
  if (!IsActive())
    return false;
  return bindings_->QueueTranslations(node_indices, translated_text);
}

bool UiAiDocumentRuntime::ApplyAutofillValues(
    base::span<const autofill::FormFieldData::FillData> fill_data) {
  if (!IsActive())
    return false;

  // Validate every renderer-local ID and node kind before queuing values,
  // so stale or malformed Autofill payloads cannot partially update a form.
  std::vector<uint32_t> node_indices;
  node_indices.reserve(fill_data.size());
  for (const autofill::FormFieldData::FillData& field : fill_data) {
    const uint64_t renderer_id = field.renderer_id.GetUnsafeValue();
    if (renderer_id == 0 ||
        renderer_id - 1 > std::numeric_limits<uint32_t>::max()) {
      return false;
    }
    node_indices.push_back(static_cast<uint32_t>(renderer_id - 1));
  }
  if (!bindings_->ValidateAutofillTargets(node_indices))
    return false;

  for (size_t index = 0; index < fill_data.size(); ++index) {
    DispatchInputEvent(
        node_indices[index],
        String::FromUtf8(base::UTF16ToUTF8(fill_data[index].value)));
  }
  return true;
}

bool UiAiDocumentRuntime::HandleCdpCommand(
    const std::string& method,
    const std::string& params_json,
    std::string* response,
    UiAiOverlayPaint* overlay) {
  if (!IsActive() || !response)
    return false;
  std::optional<ui_ai::RuntimeCdpResult> result =
      bindings_->HandleCdpCommand(method, params_json);
  if (!result)
    return false;

  response->assign(result->response_json.data(),
                   result->response_json.size());
  if (overlay) {
    overlay->op_bytes.assign(result->ops.begin(), result->ops.end());
    overlay->data.assign(result->data.begin(), result->data.end());
    overlay->record_size = result->record_size;
  }
  return true;
}

std::array<uint32_t, 3> UiAiDocumentRuntime::ReadSharedFlags() const {
  return bindings_ ? bindings_->ReadSharedFlags()
                   : std::array<uint32_t, 3>{};
}

void UiAiDocumentRuntime::ClearDeoptFlag() {
  if (bindings_)
    bindings_->ClearDeoptFlag();
}

void UiAiDocumentRuntime::DispatchPointerEvent(float x,
                                              float y,
                                              const char* kind) {
  if (IsActive())
    bindings_->DispatchPointerEvent(x, y, kind);
}

void UiAiDocumentRuntime::DispatchInputEvent(uint32_t node_idx,
                                            const String& value) {
  if (IsActive())
    bindings_->DispatchInputEvent(node_idx, value);
}

void UiAiDocumentRuntime::DispatchChangeEvent(uint32_t node_idx,
                                             const String& value) {
  if (IsActive())
    bindings_->DispatchChangeEvent(node_idx, value);
}

void UiAiDocumentRuntime::DispatchSubmit(uint32_t node_idx) {
  if (IsActive())
    bindings_->DispatchSubmit(node_idx);
}

bool UiAiDocumentRuntime::DispatchInputForLegacyControl(
    const String& id,
    const String& name,
    const String& value) {
  std::optional<uint32_t> node_idx = ResolveNodeId(id);
  if (!node_idx && !name.empty() && bindings_) {
    node_idx = bindings_->ResolveNodeByAttribute(String("name"), name);
  }
  if (!node_idx)
    return false;
  DispatchInputEvent(*node_idx, value);
  return true;
}

bool UiAiDocumentRuntime::DispatchChangeForLegacyControl(
    const String& id,
    const String& name,
    const String& value) {
  std::optional<uint32_t> node_idx = ResolveNodeId(id);
  if (!node_idx && !name.empty() && bindings_) {
    node_idx = bindings_->ResolveNodeByAttribute(String("name"), name);
  }
  if (!node_idx)
    return false;
  DispatchChangeEvent(*node_idx, value);
  return true;
}

bool UiAiDocumentRuntime::DispatchSubmitForLegacyForm(
    const String& id,
    const String& name) {
  std::optional<uint32_t> node_idx = ResolveNodeId(id);
  if (!node_idx && !name.empty() && bindings_) {
    node_idx = bindings_->ResolveNodeByAttribute(String("name"), name);
  }
  if (!node_idx)
    return false;
  DispatchSubmit(*node_idx);
  return true;
}

std::optional<uint32_t> UiAiDocumentRuntime::ResolveNodeId(
    const String& id) const {
  if (!IsActive())
    return std::nullopt;
  return bindings_->ResolveNodeId(id);
}

void UiAiDocumentRuntime::Dispose() {
  if (bindings_)
    bindings_->DetachFromFrameView();
  bindings_.reset();
}

void UiAiDocumentRuntime::Trace(Visitor* visitor) const {
  Supplement<LocalDOMWindow>::Trace(visitor);
}

}  // namespace blink
