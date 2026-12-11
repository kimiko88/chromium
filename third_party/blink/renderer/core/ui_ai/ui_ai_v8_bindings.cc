// Copyright 2026
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "third_party/blink/renderer/core/ui_ai/ui_ai_v8_bindings.h"
#include "third_party/uiai_engine/uiai_projection_adapter.h"

#include <cmath>
#include <cstring>
#include <limits>
#include <stdexcept>
#include <string>
#include <utility>

#include "base/containers/span.h"
#include "base/functional/bind.h"
#include "third_party/blink/renderer/core/frame/local_frame_view.h"
#include "third_party/blink/renderer/core/frame/local_frame.h"
#include "third_party/blink/renderer/core/frame/local_dom_window.h"
#include "third_party/blink/renderer/core/page/page.h"
#include "third_party/blink/renderer/core/page/page_animator.h"
#include "third_party/blink/renderer/platform/bindings/script_state.h"
#include "third_party/blink/renderer/platform/bindings/v8_binding.h"
#include "v8/include/v8-json.h"

namespace blink {
namespace {

rust::Str ToRustStr(const std::string& value) {
  return rust::Str(value.data(), value.size());
}

std::string FromRustString(const rust::String& value) {
  return std::string(value.data(), value.size());
}

v8::Local<v8::String> JsonString(v8::Isolate* isolate,
                                 const std::string& json) {
  return V8String(isolate, String::FromUtf8(json));
}

std::optional<uint32_t> ToUint32(v8::Local<v8::Value> value,
                                 v8::Local<v8::Context> context) {
  if (!value->IsNumber())
    return std::nullopt;
  const double number = value->NumberValue(context).FromMaybe(-1);
  if (!std::isfinite(number) || number < 0 ||
      number > std::numeric_limits<uint32_t>::max() ||
      std::floor(number) != number) {
    return std::nullopt;
  }
  return static_cast<uint32_t>(number);
}

}  // namespace

std::unique_ptr<UiAiV8Bindings> UiAiV8Bindings::CreateNative(
    ScriptState* script_state,
    const std::string& canonical_source,
    float viewport_width,
    float viewport_height,
    TextMeasureCallback text_measure,
    FrameInvalidationCallback frame_invalidation) {
  CHECK(script_state);
  auto runtime = ui_ai::create_native_runtime(
      ToRustStr(canonical_source), viewport_width, viewport_height);
  return std::unique_ptr<UiAiV8Bindings>(new UiAiV8Bindings(
      script_state, std::move(runtime), false, std::move(text_measure),
      std::move(frame_invalidation)));
}

std::unique_ptr<UiAiV8Bindings> UiAiV8Bindings::CreateLegacy(
    ScriptState* script_state,
    base::span<const uint8_t> blink_snapshot,
    float viewport_width,
    float viewport_height,
    TextMeasureCallback text_measure,
    FrameInvalidationCallback frame_invalidation) {
  CHECK(script_state);
  auto runtime = ui_ai::create_legacy_runtime(
      rust::Slice<const uint8_t>(blink_snapshot.data(), blink_snapshot.size()),
      viewport_width, viewport_height);
  return std::unique_ptr<UiAiV8Bindings>(new UiAiV8Bindings(
      script_state, std::move(runtime), true, std::move(text_measure),
      std::move(frame_invalidation)));
}

UiAiV8Bindings::UiAiV8Bindings(
    ScriptState* script_state,
    rust::Box<ui_ai::UiAiRuntime> runtime,
    bool is_legacy_page,
    TextMeasureCallback text_measure,
    FrameInvalidationCallback frame_invalidation)
    : script_state_(script_state),
      runtime_(std::move(runtime)),
      is_legacy_page_(is_legacy_page),
      text_measure_(std::move(text_measure)),
      frame_invalidation_(std::move(frame_invalidation)) {}

UiAiV8Bindings::~UiAiV8Bindings() {
  DetachFromFrameView();
  event_batch_callback_.Reset();
  host_object_.Reset();
  shared_flags_buffer_.Reset();
  script_state_ = nullptr;
}

bool UiAiV8Bindings::Install(const String& legacy_dom_shim_source) {
  if (!script_state_ || script_state_->ContextIsEmpty())
    return false;
  // A ForceDeopt result is not a partially successful UI-AI scene. Keep the
  // original Blink document and its native DOM/event path active.
  if (is_legacy_page_ && RequiresBlinkFallback())
    return false;

  ScriptState::Scope scope(script_state_);
  v8::Isolate* isolate = script_state_->GetIsolate();
  v8::Local<v8::Context> context = script_state_->GetContext();
  v8::Local<v8::Object> host = v8::Object::New(isolate);

  // The shim sets shared_flags[2] when it observes a DOM operation that
  // cannot be represented in the immutable scene graph. The host samples
  // this realm-owned buffer at the pre-frame lifecycle boundary.
  if (shared_flags_buffer_.IsEmpty()) {
    std::shared_ptr<v8::BackingStore> backing_store =
        v8::ArrayBuffer::NewBackingStore(isolate, sizeof(uint32_t) * 3);
    std::memset(backing_store->Data(), 0, backing_store->ByteLength());
    shared_flags_buffer_.Reset(
        isolate, v8::ArrayBuffer::New(isolate, std::move(backing_store)));
  }
  if (!context->Global()
           ->Set(context, V8AtomicString(isolate, "__uiaiSharedFlags"),
                 shared_flags_buffer_.Get(isolate))
           .FromMaybe(false)) {
    return false;
  }

  host_object_.Reset(isolate, host);
  if (!host->Set(context, V8AtomicString(isolate, "isLegacyPage"),
                 v8::Boolean::New(isolate, is_legacy_page_)).FromMaybe(false)) {
    return false;
  }
  const struct {
    const char* name;
    v8::FunctionCallback callback;
  } functions[] = {
      {"signalGet", SignalGetCallback},
      {"queueSignal", SignalSetCallback},
      {"getBox", GetBoxCallback},
      {"resolveId", ResolveIdCallback},
      {"queryLegacyAttribute", QueryAttributeCallback},
      {"getNodeInfo", GetNodeInfoCallback},
      {"getText", GetTextCallback},
      {"getValue", GetValueCallback},
      {"getAttribute", GetAttributeCallback},
      {"getProperty", GetPropertyCallback},
      {"hasClass", HasClassCallback},
      {"queueText", QueueTextCallback},
      {"queueValue", QueueValueCallback},
      {"queueProperty", QueuePropertyCallback},
      {"queueToggleClass", ToggleClassCallback},
      {"setEventBatchCallback", SetEventBatchCallback},
      {"scheduleCommit", ScheduleCommitCallback},
      {"dispatchClick", DispatchClickCallback},
  };

  for (const auto& entry : functions) {
    v8::Local<v8::Function> function;
    if (!v8::Function::New(context, entry.callback,
                           v8::External::New(isolate, this))
             .ToLocal(&function)) {
      return false;
    }
    if (!host->Set(context, V8AtomicString(isolate, entry.name), function)
             .FromMaybe(false)) {
      return false;
    }
  }

  if (!context->Global()
           ->Set(context, V8AtomicString(isolate, "__uiaiHost"), host)
           .FromMaybe(false)) {
    return false;
  }

  v8::Local<v8::String> source = V8String(isolate, legacy_dom_shim_source);
  v8::Local<v8::Script> script;
  if (!v8::Script::Compile(context, source).ToLocal(&script))
    return false;
  v8::Local<v8::Value> result;
  if (!script->Run(context).ToLocal(&result))
    return false;

  if (LocalDOMWindow* window = LocalDOMWindow::From(script_state_)) {
    if (LocalFrame* frame = window->GetFrame()) {
      if (LocalFrameView* view = frame->View())
        AttachToFrameView(*view);
    }
  }
  return true;
}

void UiAiV8Bindings::AttachToFrameView(LocalFrameView& frame_view) {
  DetachFromFrameView();
  frame_view_ = &frame_view;
  if (commit_scheduled_)
    ScheduleFrameCommit();
}

void UiAiV8Bindings::DetachFromFrameView() {
  weak_factory_.InvalidateWeakPtrs();
  if (frame_view_ && frame_commit_task_enqueued_) {
    // Start-of-lifecycle tasks are one-shot and hold only a WeakPtr, so
    // invalidating the factory makes a queued closure a no-op.
  }
  frame_commit_task_enqueued_ = false;
  frame_view_ = nullptr;
}

void UiAiV8Bindings::ScheduleFrameCommit() {
  if (!frame_view_ || frame_commit_task_enqueued_ || !commit_scheduled_)
    return;
  frame_commit_task_enqueued_ = true;
  frame_view_->EnqueueStartOfLifecycleTask(
      base::BindOnce(&UiAiV8Bindings::RunScheduledCommit,
                     weak_factory_.GetWeakPtr()));
  // EnqueueStartOfLifecycleTask does not itself request a BeginMainFrame.
  // Ask the owning page for one so the task is guaranteed to run.
  if (Page* page = frame_view_->GetPage()) {
    page->Animator().ScheduleVisualUpdate(&frame_view_->GetFrame());
  }
}

void UiAiV8Bindings::RunScheduledCommit() {
  frame_commit_task_enqueued_ = false;
  CommitBeforeFrame();
}

bool UiAiV8Bindings::CommitBeforeFrame() {
  if (!script_state_ || script_state_->ContextIsEmpty() || !commit_scheduled_)
    return false;

  ScriptState::Scope scope(script_state_);
  commit_scheduled_ = false;

  const std::array<uint32_t, 3> shared_flags = ReadSharedFlags();
  if (shared_flags[2] == 1) {
    // Dirty flag value 3 is reserved by the Blink adapter for speculative
    // deoptimization. No UI-AI layout or paint is performed for this frame.
    deopt_requested_ = true;
    const std::string reason =
        shared_flags[1] == 1 ? "Element.attachShadow" :
        shared_flags[1] == 2 ? "Document.write/open" :
        shared_flags[1] == 3 ? "Element.innerHTML/insertAdjacentHTML" :
        "unsupported DOM mutation";
    if (frame_invalidation_) {
      frame_invalidation_.Run(
          /*dirty_flag=*/3, /*layout_generation=*/0,
          String::FromUtf8(CapturePreservedStateJson(reason)));
    }
    return true;
  }

  ui_ai::RuntimeFrameResult result;
  try {
    result = ui_ai::runtime_commit_batch(*runtime_);
  } catch (const std::exception& exception) {
    commit_scheduled_ = true;
    ThrowException(exception.what());
    return false;
  }

  if (result.dirty_flag != 0 && frame_invalidation_) {
    frame_invalidation_.Run(result.dirty_flag, result.layout_generation,
                            String::FromUtf8(FromRustString(result.scene_updates_json)));
  }

  if (!result.events_json.empty() && !event_batch_callback_.IsEmpty()) {
    v8::Isolate* isolate = script_state_->GetIsolate();
    v8::Local<v8::Context> context = script_state_->GetContext();
    v8::Local<v8::Function> callback =
        event_batch_callback_.Get(isolate);
    v8::Local<v8::Value> event_batch =
        ParseJson(FromRustString(result.events_json));
    v8::Local<v8::Value> argv[] = {event_batch};
    v8::Local<v8::Value> ignored;
    if (!callback->Call(context, context->Global(), 1, argv).ToLocal(&ignored))
      return false;
  }
  return true;
}

void UiAiV8Bindings::DispatchPointerEvent(float x,
                                         float y,
                                         const char* kind) {
  if (!script_state_)
    return;
  ScriptState::Scope scope(script_state_);
  ui_ai::runtime_dispatch_pointer(*runtime_, x, y, ToRustStr(std::string(kind)));
  commit_scheduled_ = true;
  ScheduleFrameCommit();
}

void UiAiV8Bindings::DispatchInputEvent(uint32_t node_idx,
                                        const String& value) {
  if (!script_state_)
    return;
  ScriptState::Scope scope(script_state_);
  const std::string utf8 = value.Utf8();
  ui_ai::runtime_dispatch_input(*runtime_, node_idx, ToRustStr(utf8));
  commit_scheduled_ = true;
  ScheduleFrameCommit();
}

void UiAiV8Bindings::DispatchChangeEvent(uint32_t node_idx,
                                         const String& value) {
  if (!script_state_)
    return;
  ScriptState::Scope scope(script_state_);
  const std::string utf8 = value.Utf8();
  ui_ai::runtime_dispatch_change(*runtime_, node_idx, ToRustStr(utf8));
  commit_scheduled_ = true;
  ScheduleFrameCommit();
}

void UiAiV8Bindings::DispatchSubmit(uint32_t node_idx) {
  if (!script_state_)
    return;
  ScriptState::Scope scope(script_state_);
  ui_ai::runtime_dispatch_submit(*runtime_, node_idx);
  commit_scheduled_ = true;
  ScheduleFrameCommit();
}

bool UiAiV8Bindings::ValidateAutofillTargets(
    base::span<const uint32_t> node_indices) const {
  if (RequiresBlinkFallback())
    return false;
  try {
    return ui_ai::runtime_validate_autofill_targets(
        *runtime_,
        rust::Slice<const uint32_t>(node_indices.data(), node_indices.size()));
  } catch (const std::exception&) {
    return false;
  }
}

bool UiAiV8Bindings::ApplyAutofillValues(
    base::span<const uint32_t> node_indices,
    base::span<const String> values) {
  if (RequiresBlinkFallback() || node_indices.size() != values.size() ||
      !ValidateAutofillTargets(node_indices)) {
    return false;
  }

  std::string packed_utf8;
  std::vector<uint32_t> byte_offsets;
  byte_offsets.reserve(values.size() + 1);
  byte_offsets.push_back(0);
  constexpr size_t kMaxPackedSize = std::numeric_limits<uint32_t>::max();

  try {
    for (const String& value : values) {
      std::string utf8 = value.Utf8();
      if (packed_utf8.size() > kMaxPackedSize ||
          utf8.size() > kMaxPackedSize - packed_utf8.size()) {
        return false;
      }
      packed_utf8.append(utf8);
      byte_offsets.push_back(static_cast<uint32_t>(packed_utf8.size()));
    }
    ui_ai::runtime_apply_autofill(
        *runtime_,
        rust::Slice<const uint32_t>(node_indices.data(), node_indices.size()),
        ToRustStr(packed_utf8),
        rust::Slice<const uint32_t>(byte_offsets.data(), byte_offsets.size()));
    commit_scheduled_ = true;
    ScheduleFrameCommit();
    return true;
  } catch (const std::exception&) {
    return false;
  }
}

bool UiAiV8Bindings::RequiresBlinkFallback() const {
  return deopt_requested_ || ui_ai::runtime_requires_blink_fallback(*runtime_);
}

bool UiAiV8Bindings::UpdateViewportConstraints(float width, float height) {
  if (RequiresBlinkFallback() || !std::isfinite(width) ||
      !std::isfinite(height) || width <= 0.0f || height <= 0.0f) {
    return false;
  }
  try {
    ui_ai::runtime_update_viewport(*runtime_, width, height);
    return true;
  } catch (const std::exception&) {
    return false;
  }
}

uint64_t UiAiV8Bindings::PaintGeneration() const {
  return ui_ai::runtime_paint_generation(*runtime_);
}

std::optional<UiAiPaintFrame> UiAiV8Bindings::BuildPaintFrame() const {
  if (RequiresBlinkFallback())
    return std::nullopt;

  try {
    ui_ai::RuntimePaintFrame runtime_frame =
        ui_ai::runtime_emit_paint(*runtime_);
    if (runtime_frame.record_size != 100 ||
        runtime_frame.ops.empty() ||
        runtime_frame.ops.size() % runtime_frame.record_size != 0 ||
        !std::isfinite(runtime_frame.content_width) ||
        !std::isfinite(runtime_frame.content_height) ||
        runtime_frame.content_width <= 0.0f ||
        runtime_frame.content_height <= 0.0f) {
      return std::nullopt;
    }

    UiAiPaintFrame frame;
    frame.op_bytes.assign(runtime_frame.ops.begin(), runtime_frame.ops.end());
    frame.data.assign(runtime_frame.data.begin(), runtime_frame.data.end());
    frame.record_size = runtime_frame.record_size;
    frame.content_width = runtime_frame.content_width;
    frame.content_height = runtime_frame.content_height;
    frame.generation = runtime_frame.generation;
    return frame;
  } catch (const std::exception&) {
    // A paint export error is a speculative fast-path miss. Blink remains the
    // authoritative renderer for this frame.
    return std::nullopt;
  }
}

std::optional<std::string> UiAiV8Bindings::BuildAXTreeUpdateJson() const {
  if (RequiresBlinkFallback())
    return std::nullopt;
  try {
    return FromRustString(ui_ai::runtime_ax_tree_json(*runtime_));
  } catch (const std::exception&) {
    return std::nullopt;
  }
}

std::optional<std::string> UiAiV8Bindings::BuildAutofillFormsJson() const {
  if (RequiresBlinkFallback())
    return std::nullopt;
  try {
    return FromRustString(ui_ai::runtime_autofill_forms_json(*runtime_));
  } catch (const std::exception&) {
    return std::nullopt;
  }
}

std::optional<std::string> UiAiV8Bindings::FindTextMatchesJson(
    const String& query,
    bool case_sensitive) const {
  if (RequiresBlinkFallback())
    return std::nullopt;
  try {
    const std::string utf8 = query.Utf8();
    return FromRustString(ui_ai::runtime_find_text(
        *runtime_, ToRustStr(utf8), case_sensitive));
  } catch (const std::exception&) {
    return std::nullopt;
  }
}

String UiAiV8Bindings::CopySelectedText(float start_x,
                                        float start_y,
                                        float end_x,
                                        float end_y) const {
  if (RequiresBlinkFallback() ||
      !std::isfinite(start_x) || !std::isfinite(start_y) ||
      !std::isfinite(end_x) || !std::isfinite(end_y)) {
    return String();
  }
  try {
    return String::FromUtf8(FromRustString(ui_ai::runtime_copy_selection(
        *runtime_, start_x, start_y, end_x, end_y)));
  } catch (const std::exception&) {
    return String();
  }
}

std::optional<std::string>
UiAiV8Bindings::ExtractTranslatableUnitsJson() const {
  if (RequiresBlinkFallback())
    return std::nullopt;
  try {
    return FromRustString(
        ui_ai::runtime_translatable_units_json(*runtime_));
  } catch (const std::exception&) {
    return std::nullopt;
  }
}

bool UiAiV8Bindings::QueueTranslations(
    base::span<const uint32_t> node_indices,
    base::span<const String> translated_text) {
  if (RequiresBlinkFallback() ||
      node_indices.size() != translated_text.size() ||
      !text_measure_) {
    return false;
  }

  std::string packed_utf8;
  std::vector<uint32_t> byte_offsets;
  byte_offsets.reserve(translated_text.size() + 1);
  byte_offsets.push_back(0);

  try {
    for (size_t index = 0; index < translated_text.size(); ++index) {
      const uint32_t node_idx = node_indices[index];
      const String& text = translated_text[index];
      std::optional<gfx::SizeF> metrics = text_measure_.Run(node_idx, text);
      if (!metrics || !std::isfinite(metrics->width()) ||
          !std::isfinite(metrics->height()) || metrics->width() < 0.0f ||
          metrics->height() < 0.0f) {
        return false;
      }

      std::string utf8 = text.Utf8();
      const size_t max_packed_size =
          std::numeric_limits<uint32_t>::max();
      if (packed_utf8.size() > max_packed_size ||
          utf8.size() > max_packed_size - packed_utf8.size()) {
        return false;
      }
      packed_utf8.append(utf8);
      byte_offsets.push_back(static_cast<uint32_t>(packed_utf8.size()));
      ui_ai::runtime_set_text_metrics(
          *runtime_, node_idx, metrics->width(), metrics->height());
    }

    ui_ai::runtime_queue_translations(
        *runtime_,
        rust::Slice<const uint32_t>(node_indices.data(), node_indices.size()),
        ToRustStr(packed_utf8),
        rust::Slice<const uint32_t>(byte_offsets.data(), byte_offsets.size()));
    commit_scheduled_ = true;
    ScheduleFrameCommit();
    return true;
  } catch (const std::exception&) {
    return false;
  }
}

std::optional<ui_ai::RuntimeCdpResult> UiAiV8Bindings::HandleCdpCommand(
    const std::string& method,
    const std::string& params_json) {
  if (RequiresBlinkFallback())
    return std::nullopt;
  try {
    return ui_ai::runtime_handle_cdp_command(
        *runtime_, ToRustStr(method), ToRustStr(params_json));
  } catch (const std::exception&) {
    return std::nullopt;
  }
}

std::optional<UiAiOverlayPaint> UiAiV8Bindings::BuildSelectionPaint(
    float start_x,
    float start_y,
    float end_x,
    float end_y,
    uint32_t rgba_color) const {
  if (RequiresBlinkFallback() ||
      !std::isfinite(start_x) || !std::isfinite(start_y) ||
      !std::isfinite(end_x) || !std::isfinite(end_y)) {
    return std::nullopt;
  }
  try {
    const ui_ai::RuntimePaintFrame frame = ui_ai::runtime_selection_paint(
        *runtime_, start_x, start_y, end_x, end_y, rgba_color);
    if (frame.record_size != 100 || frame.ops.empty() ||
        frame.ops.size() % frame.record_size != 0) {
      return std::nullopt;
    }
    UiAiOverlayPaint paint;
    paint.op_bytes.assign(frame.ops.begin(), frame.ops.end());
    paint.data.assign(frame.data.begin(), frame.data.end());
    paint.record_size = frame.record_size;
    return paint;
  } catch (const std::exception&) {
    return std::nullopt;
  }
}

std::optional<ui::AXTreeUpdate> UiAiV8Bindings::BuildAXTreeUpdate() const {
  const std::optional<std::string> json = BuildAXTreeUpdateJson();
  if (!json)
    return std::nullopt;
  ui::AXTreeUpdate update;
  if (!uiai::BuildAXTreeUpdateFromJson(*json, &update))
    return std::nullopt;
  return update;
}

std::optional<std::vector<autofill::FormData>>
UiAiV8Bindings::BuildAutofillForms(const GURL& document_url) const {
  const std::optional<std::string> json = BuildAutofillFormsJson();
  if (!json)
    return std::nullopt;
  std::vector<autofill::FormData> forms;
  if (!uiai::BuildAutofillFormsFromJson(*json, document_url, &forms))
    return std::nullopt;
  return forms;
}

std::array<uint32_t, 3> UiAiV8Bindings::ReadSharedFlags() const {
  std::array<uint32_t, 3> flags{};
  if (shared_flags_buffer_.IsEmpty())
    return flags;
  v8::Isolate* isolate = script_state_->GetIsolate();
  std::shared_ptr<v8::BackingStore> backing =
      shared_flags_buffer_.Get(isolate)->GetBackingStore();
  if (!backing || backing->ByteLength() < sizeof(flags))
    return flags;
  std::memcpy(flags.data(), backing->Data(), sizeof(flags));
  return flags;
}

void UiAiV8Bindings::ClearDeoptFlag() {
  if (shared_flags_buffer_.IsEmpty())
    return;
  v8::Isolate* isolate = script_state_->GetIsolate();
  std::shared_ptr<v8::BackingStore> backing =
      shared_flags_buffer_.Get(isolate)->GetBackingStore();
  if (!backing || backing->ByteLength() < sizeof(uint32_t) * 3)
    return;
  auto* flags = static_cast<uint32_t*>(backing->Data());
  flags[2] = 0;
}

std::optional<uint32_t> UiAiV8Bindings::ResolveNodeId(const String& id) const {
  const std::string utf8 = id.Utf8();
  const int64_t index =
      ui_ai::runtime_resolve_id(*runtime_, ToRustStr(utf8));
  if (index < 0 || index > std::numeric_limits<uint32_t>::max())
    return std::nullopt;
  return static_cast<uint32_t>(index);
}

std::optional<uint32_t> UiAiV8Bindings::ResolveNodeByAttribute(
    const String& name,
    const String& value) const {
  const std::string name_utf8 = name.Utf8();
  const std::string value_utf8 = value.Utf8();
  const int64_t index = ui_ai::runtime_resolve_unique_attribute(
      *runtime_, ToRustStr(name_utf8), ToRustStr(value_utf8));
  if (index < 0 || index > std::numeric_limits<uint32_t>::max())
    return std::nullopt;
  return static_cast<uint32_t>(index);
}

UiAiV8Bindings* UiAiV8Bindings::FromCallback(
    const v8::FunctionCallbackInfo<v8::Value>& info) {
  if (info.Data().IsEmpty() || !info.Data()->IsExternal())
    return nullptr;
  return static_cast<UiAiV8Bindings*>(
      info.Data().As<v8::External>()->Value());
}

void UiAiV8Bindings::ThrowException(const std::string& message) const {
  v8::Isolate* isolate = script_state_->GetIsolate();
  isolate->ThrowException(v8::Exception::Error(
      V8String(isolate, String::FromUtf8(message))));
}

std::string UiAiV8Bindings::ToUtf8(v8::Local<v8::Value> value) const {
  v8::Isolate* isolate = script_state_->GetIsolate();
  v8::String::Utf8Value utf8(isolate, value);
  if (!*utf8)
    return {};
  return std::string(*utf8, static_cast<size_t>(utf8.length()));
}

v8::Local<v8::Value> UiAiV8Bindings::ParseJson(
    const std::string& json) const {
  v8::Isolate* isolate = script_state_->GetIsolate();
  v8::Local<v8::Context> context = script_state_->GetContext();
  v8::Local<v8::Value> parsed;
  if (!v8::JSON::Parse(context, JsonString(isolate, json)).ToLocal(&parsed))
    return v8::Null(isolate);
  return parsed;
}

void UiAiV8Bindings::SetReturnJson(
    const v8::FunctionCallbackInfo<v8::Value>& info,
    const std::string& json) const {
  info.GetReturnValue().Set(ParseJson(json));
}

std::string UiAiV8Bindings::CapturePreservedStateJson(
    const std::string& reason) const {
  if (!script_state_ || script_state_->ContextIsEmpty())
    return "{}";
  v8::Isolate* isolate = script_state_->GetIsolate();
  v8::Local<v8::Context> context = script_state_->GetContext();
  v8::Local<v8::Value> capture;
  if (!context->Global()
           ->Get(context, V8AtomicString(isolate, "__uiaiCapturePreservedState"))
           .ToLocal(&capture) ||
      !capture->IsFunction()) {
    return "{}";
  }
  v8::Local<v8::Value> argv[] = {
      V8String(isolate, String::FromUtf8(reason))};
  v8::Local<v8::Value> result;
  if (!capture.As<v8::Function>()
           ->Call(context, context->Global(), 1, argv)
           .ToLocal(&result)) {
    return "{}";
  }
  return ToUtf8(result);
}

void UiAiV8Bindings::QueueText(uint32_t node_idx, const String& value) {
  if (!text_measure_) {
    throw std::runtime_error(
        "textContent update requires a Blink shaping/measurement callback");
  }
  std::optional<gfx::SizeF> size = text_measure_.Run(node_idx, value);
  if (!size) {
    throw std::runtime_error("Blink could not measure the updated UI-AI text");
  }
  const std::string utf8 = value.Utf8();
  // Validate/store Blink's fresh measurement before exposing the text patch
  // to the batch. A failed metric update must not leave an orphan mutation.
  ui_ai::runtime_set_text_metrics(*runtime_, node_idx, size->width(),
                                  size->height());
  ui_ai::runtime_queue_text(*runtime_, node_idx, ToRustStr(utf8));
  commit_scheduled_ = true;
  ScheduleFrameCommit();
}

void UiAiV8Bindings::QueueInput(uint32_t node_idx,
                               const String& value,
                               bool change) {
  const std::string utf8(value.Utf8().data());
  if (change) {
    ui_ai::runtime_dispatch_change(*runtime_, node_idx, ToRustStr(utf8));
  } else {
    ui_ai::runtime_dispatch_input(*runtime_, node_idx, ToRustStr(utf8));
  }
  commit_scheduled_ = true;
}

bool UiAiV8Bindings::AddHostFunction(const char* name,
                                    v8::FunctionCallback callback) {
  if (!script_state_ || host_object_.IsEmpty())
    return false;
  v8::Isolate* isolate = script_state_->GetIsolate();
  v8::Local<v8::Context> context = script_state_->GetContext();
  v8::Local<v8::Function> function;
  if (!v8::Function::New(context, callback,
                         v8::External::New(isolate, this))
           .ToLocal(&function)) {
    return false;
  }
  return host_object_.Get(isolate)
      ->Set(context, V8AtomicString(isolate, name), function)
      .FromMaybe(false);
}

void UiAiV8Bindings::SignalGetCallback(
    const v8::FunctionCallbackInfo<v8::Value>& info) {
  UiAiV8Bindings* self = FromCallback(info);
  if (!self || info.Length() < 1)
    return;
  const std::string name = self->ToUtf8(info[0]);
  self->SetReturnJson(info, FromRustString(
      ui_ai::runtime_signal_get(*self->runtime_, ToRustStr(name))));
}

void UiAiV8Bindings::SignalSetCallback(
    const v8::FunctionCallbackInfo<v8::Value>& info) {
  UiAiV8Bindings* self = FromCallback(info);
  if (!self || info.Length() < 2)
    return;
  try {
    const std::string name = self->ToUtf8(info[0]);
    std::string value;
    if (info[1]->IsString()) {
      value = self->ToUtf8(info[1]);
    } else if (info[1]->IsBoolean()) {
      value = info[1]->BooleanValue(info.GetIsolate()) ? "true" : "false";
    } else {
      value = self->ToUtf8(info[1]);
    }
    ui_ai::runtime_signal_set(*self->runtime_, ToRustStr(name),
                              ToRustStr(value));
    self->commit_scheduled_ = true;
    self->ScheduleFrameCommit();
  } catch (const std::exception& exception) {
    self->ThrowException(exception.what());
  }
}

void UiAiV8Bindings::GetBoxCallback(
    const v8::FunctionCallbackInfo<v8::Value>& info) {
  UiAiV8Bindings* self = FromCallback(info);
  if (!self || info.Length() < 1)
    return;
  std::string json = "null";
  if (info[0]->IsNumber()) {
    auto index = ToUint32(info[0], self->script_state_->GetContext());
    if (index) {
      json = FromRustString(
          ui_ai::runtime_get_box_for_node(*self->runtime_, *index));
    }
  } else {
    const std::string id = self->ToUtf8(info[0]);
    json = FromRustString(
        ui_ai::runtime_get_box(*self->runtime_, ToRustStr(id)));
  }
  self->SetReturnJson(info, json);
}

void UiAiV8Bindings::ResolveIdCallback(
    const v8::FunctionCallbackInfo<v8::Value>& info) {
  UiAiV8Bindings* self = FromCallback(info);
  if (!self || info.Length() < 1)
    return;
  const std::string id = self->ToUtf8(info[0]);
  const int64_t index =
      ui_ai::runtime_resolve_id(*self->runtime_, ToRustStr(id));
  if (index < 0) {
    info.GetReturnValue().Set(v8::Null(info.GetIsolate()));
  } else {
    info.GetReturnValue().Set(v8::Number::New(info.GetIsolate(), index));
  }
}

void UiAiV8Bindings::QueryAttributeCallback(
    const v8::FunctionCallbackInfo<v8::Value>& info) {
  UiAiV8Bindings* self = FromCallback(info);
  if (!self || info.Length() < 1)
    return;
  const std::string name = self->ToUtf8(info[0]);
  const std::string value = info.Length() > 1 ? self->ToUtf8(info[1]) : "";
  self->SetReturnJson(info, FromRustString(
      ui_ai::runtime_query_attribute(*self->runtime_, ToRustStr(name),
                                     ToRustStr(value))));
}

void UiAiV8Bindings::GetNodeInfoCallback(
    const v8::FunctionCallbackInfo<v8::Value>& info) {
  UiAiV8Bindings* self = FromCallback(info);
  if (!self || info.Length() < 1)
    return;
  auto index = ToUint32(info[0], self->script_state_->GetContext());
  if (!index) {
    info.GetReturnValue().Set(v8::Null(info.GetIsolate()));
    return;
  }
  self->SetReturnJson(info, FromRustString(
      ui_ai::runtime_get_node_info(*self->runtime_, *index)));
}

void UiAiV8Bindings::GetTextCallback(
    const v8::FunctionCallbackInfo<v8::Value>& info) {
  UiAiV8Bindings* self = FromCallback(info);
  if (!self || info.Length() < 1)
    return;
  auto index = ToUint32(info[0], self->script_state_->GetContext());
  if (!index) {
    info.GetReturnValue().Set(v8::Null(info.GetIsolate()));
    return;
  }
  self->SetReturnJson(info, FromRustString(
      ui_ai::runtime_get_text(*self->runtime_, *index)));
}

void UiAiV8Bindings::GetValueCallback(
    const v8::FunctionCallbackInfo<v8::Value>& info) {
  UiAiV8Bindings* self = FromCallback(info);
  if (!self || info.Length() < 1)
    return;
  auto index = ToUint32(info[0], self->script_state_->GetContext());
  if (!index) {
    info.GetReturnValue().Set(v8::Null(info.GetIsolate()));
    return;
  }
  self->SetReturnJson(info, FromRustString(
      ui_ai::runtime_get_value(*self->runtime_, *index)));
}

void UiAiV8Bindings::GetAttributeCallback(
    const v8::FunctionCallbackInfo<v8::Value>& info) {
  UiAiV8Bindings* self = FromCallback(info);
  if (!self || info.Length() < 2)
    return;
  auto index = ToUint32(info[0], self->script_state_->GetContext());
  if (!index) {
    info.GetReturnValue().Set(v8::Null(info.GetIsolate()));
    return;
  }
  const std::string name = self->ToUtf8(info[1]);
  self->SetReturnJson(info, FromRustString(
      ui_ai::runtime_get_attribute(*self->runtime_, *index,
                                   ToRustStr(name))));
}

void UiAiV8Bindings::GetPropertyCallback(
    const v8::FunctionCallbackInfo<v8::Value>& info) {
  UiAiV8Bindings* self = FromCallback(info);
  if (!self || info.Length() < 2)
    return;
  auto index = ToUint32(info[0], self->script_state_->GetContext());
  if (!index) {
    info.GetReturnValue().Set(v8::Null(info.GetIsolate()));
    return;
  }
  const std::string property = self->ToUtf8(info[1]);
  self->SetReturnJson(info, FromRustString(
      ui_ai::runtime_get_property(*self->runtime_, *index,
                                  ToRustStr(property))));
}

void UiAiV8Bindings::HasClassCallback(
    const v8::FunctionCallbackInfo<v8::Value>& info) {
  UiAiV8Bindings* self = FromCallback(info);
  if (!self || info.Length() < 2)
    return;
  auto index = ToUint32(info[0], self->script_state_->GetContext());
  if (!index) {
    info.GetReturnValue().Set(false);
    return;
  }
  const std::string class_name = self->ToUtf8(info[1]);
  info.GetReturnValue().Set(ui_ai::runtime_has_class(
      *self->runtime_, *index, ToRustStr(class_name)));
}

void UiAiV8Bindings::QueueTextCallback(
    const v8::FunctionCallbackInfo<v8::Value>& info) {
  UiAiV8Bindings* self = FromCallback(info);
  if (!self || info.Length() < 2)
    return;
  try {
    auto index = ToUint32(info[0], self->script_state_->GetContext());
    if (!index)
      throw std::runtime_error("invalid UI-AI node index");
    self->QueueText(*index, String::FromUtf8(self->ToUtf8(info[1])));
  } catch (const std::exception& exception) {
    self->ThrowException(exception.what());
  }
}

void UiAiV8Bindings::QueueValueCallback(
    const v8::FunctionCallbackInfo<v8::Value>& info) {
  UiAiV8Bindings* self = FromCallback(info);
  if (!self || info.Length() < 2)
    return;
  try {
    auto index = ToUint32(info[0], self->script_state_->GetContext());
    if (!index)
      throw std::runtime_error("invalid UI-AI node index");
    const std::string value = self->ToUtf8(info[1]);
    ui_ai::runtime_queue_value(*self->runtime_, *index, ToRustStr(value));
    self->commit_scheduled_ = true;
    self->ScheduleFrameCommit();
  } catch (const std::exception& exception) {
    self->ThrowException(exception.what());
  }
}

void UiAiV8Bindings::QueuePropertyCallback(
    const v8::FunctionCallbackInfo<v8::Value>& info) {
  UiAiV8Bindings* self = FromCallback(info);
  if (!self || info.Length() < 3)
    return;
  try {
    auto index = ToUint32(info[0], self->script_state_->GetContext());
    if (!index)
      throw std::runtime_error("invalid UI-AI node index");
    const std::string property = self->ToUtf8(info[1]);
    const std::string value = self->ToUtf8(info[2]);
    ui_ai::runtime_queue_property(*self->runtime_, *index,
                                  ToRustStr(property), ToRustStr(value));
    self->commit_scheduled_ = true;
  } catch (const std::exception& exception) {
    self->ThrowException(exception.what());
  }
}

void UiAiV8Bindings::ToggleClassCallback(
    const v8::FunctionCallbackInfo<v8::Value>& info) {
  UiAiV8Bindings* self = FromCallback(info);
  if (!self || info.Length() < 2)
    return;
  try {
    auto index = ToUint32(info[0], self->script_state_->GetContext());
    if (!index)
      throw std::runtime_error("invalid UI-AI node index");
    const std::string class_name = self->ToUtf8(info[1]);
    int8_t force = -1;
    if (info.Length() > 2 && info[2]->IsBoolean())
      force = info[2]->BooleanValue(info.GetIsolate()) ? 1 : 0;
    ui_ai::runtime_toggle_class(*self->runtime_, *index,
                                ToRustStr(class_name), force);
    self->commit_scheduled_ = true;
  } catch (const std::exception& exception) {
    self->ThrowException(exception.what());
  }
}

void UiAiV8Bindings::SetEventBatchCallback(
    const v8::FunctionCallbackInfo<v8::Value>& info) {
  UiAiV8Bindings* self = FromCallback(info);
  if (!self || info.Length() < 1 || !info[0]->IsFunction())
    return;
  self->event_batch_callback_.Reset(
      info.GetIsolate(), info[0].As<v8::Function>());
}

void UiAiV8Bindings::ScheduleCommitCallback(
    const v8::FunctionCallbackInfo<v8::Value>& info) {
  UiAiV8Bindings* self = FromCallback(info);
  if (self) {
    self->commit_scheduled_ = true;
    self->ScheduleFrameCommit();
  }
}

void UiAiV8Bindings::DispatchClickCallback(
    const v8::FunctionCallbackInfo<v8::Value>& info) {
  UiAiV8Bindings* self = FromCallback(info);
  if (!self || info.Length() < 1)
    return;
  auto index = ToUint32(info[0], self->script_state_->GetContext());
  if (!index)
    return;
  const std::string box =
      FromRustString(ui_ai::runtime_get_box_for_node(*self->runtime_, *index));
  v8::Local<v8::Value> parsed = self->ParseJson(box);
  if (!parsed->IsObject())
    return;
  v8::Local<v8::Context> context = self->script_state_->GetContext();
  v8::Local<v8::Object> object = parsed.As<v8::Object>();
  v8::Local<v8::Value> x_value;
  v8::Local<v8::Value> y_value;
  v8::Local<v8::Value> w_value;
  v8::Local<v8::Value> h_value;
  if (!object->Get(context, V8AtomicString(info.GetIsolate(), "x")).ToLocal(&x_value) ||
      !object->Get(context, V8AtomicString(info.GetIsolate(), "y")).ToLocal(&y_value) ||
      !object->Get(context, V8AtomicString(info.GetIsolate(), "w")).ToLocal(&w_value) ||
      !object->Get(context, V8AtomicString(info.GetIsolate(), "h")).ToLocal(&h_value)) {
    return;
  }
  const double x = x_value->NumberValue(context).FromMaybe(0);
  const double y = y_value->NumberValue(context).FromMaybe(0);
  const double width = w_value->NumberValue(context).FromMaybe(0);
  const double height = h_value->NumberValue(context).FromMaybe(0);
  ui_ai::runtime_dispatch_pointer(
      *self->runtime_, static_cast<float>(x + width / 2),
      static_cast<float>(y + height / 2), rust::Str("click"));
  self->commit_scheduled_ = true;
  self->ScheduleFrameCommit();
}

}  // namespace blink
