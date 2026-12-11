// Copyright 2026
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "third_party/uiai_engine/uiai_document_host.h"

#include <algorithm>
#include <cmath>
#include <string>
#include <utility>

#include "base/files/file_util.h"
#include "base/hash/sha256.h"

namespace uiai {
namespace {

DocumentMode ToDocumentMode(uint32_t mode) {
  switch (mode) {
    case 1:
      return DocumentMode::kSgbinFastPath;
    case 2:
      return DocumentMode::kBlinkFallback;
    default:
      return DocumentMode::kProbing;
  }
}

std::string NormalizePathname(const std::string& pathname) {
  const size_t suffix = pathname.find_first_of("?#");
  std::string normalized = pathname.substr(0, suffix);
  if (normalized.empty())
    normalized = "/";
  if (normalized.front() != '/')
    normalized.insert(normalized.begin(), '/');
  while (normalized.size() > 1 && normalized.back() == '/')
    normalized.pop_back();
  return normalized;
}

}  // namespace

UiAiDocumentHost::UiAiDocumentHost(base::FilePath policy_cache_path,
                                   base::FilePath snapshot_directory)
    : engine_host_(uiai::create_engine_host()),
      policy_cache_path_(std::move(policy_cache_path)),
      snapshot_directory_(std::move(snapshot_directory)) {}

UiAiDocumentHost::~UiAiDocumentHost() = default;

DocumentMode UiAiDocumentHost::DecideNavigation(
    const std::string& document_token,
    const std::string& mime,
    const std::string& origin,
    const std::string& pathname,
    bool enable_uiai_engine,
    int32_t force_deopt_count,
    uint64_t now_ms) {
  if (!policy_cache_loaded_)
    LoadSitePolicyCache(now_ms);

  const uiai::NavigationDecision decision = uiai::decide_navigation(
      *engine_host_, rust::Str(document_token), rust::Str(mime),
      rust::Str(origin), rust::Str(pathname), enable_uiai_engine,
      force_deopt_count, now_ms);
  mode_ = ToDocumentMode(decision.mode);
  return mode_;
}

DocumentMode UiAiDocumentHost::DecideNavigationWithSnapshot(
    const std::string& document_token,
    const std::string& mime,
    const std::string& origin,
    const std::string& pathname,
    const std::string& partition_key,
    bool enable_uiai_engine,
    int32_t force_deopt_count,
    uint64_t now_ms,
    bool* snapshot_mapped) {
  if (snapshot_mapped)
    *snapshot_mapped = false;
  const DocumentMode selected = DecideNavigation(
      document_token, mime, origin, pathname, enable_uiai_engine,
      force_deopt_count, now_ms);
  // Hydrated snapshots are SPA HTML App Shells, not replacements for
  // an explicitly supplied native SGBIN/source document at the same path.
  const bool is_html_document =
      mime == "text/html" || mime.starts_with("text/html;");
  if (selected == DocumentMode::kSgbinFastPath && is_html_document &&
      !partition_key.empty()) {
    const bool mapped = MapPostHydrationSnapshot(partition_key, pathname);
    if (snapshot_mapped)
      *snapshot_mapped = mapped;
  }
  return selected;
}

bool UiAiDocumentHost::ObserveSharedFlags(
    const std::string& document_token,
    base::span<const uint32_t> shared_flags,
    uint64_t now_ms,
    const std::string& preserved_state_json) {
  const uiai::DeoptResult result = uiai::observe_shared_flags(
      *engine_host_, rust::Str(document_token),
      rust::Slice<const uint32_t>(shared_flags.data(), shared_flags.size()),
      now_ms, rust::Str(preserved_state_json));
  if (!result.requested)
    return false;

  mode_ = DocumentMode::kBlinkFallback;
  if (runtime_deopt_callback_) {
    runtime_deopt_callback_.Run(
        std::string(result.preserved_state_json.data(),
                    result.preserved_state_json.size()));
  }
  // Persist the speculative failure before control returns to the renderer,
  // so the next navigation can bypass conversion for the same site prefix.
  SaveSitePolicyCache();
  return true;
}

void UiAiDocumentHost::SetRuntimeDeoptCallback(
    RuntimeDeoptCallback callback) {
  runtime_deopt_callback_ = std::move(callback);
}

FrameWork UiAiDocumentHost::ClassifyFrameWork(uint8_t dirty_flag) const {
  if (mode_ != DocumentMode::kSgbinFastPath)
    return FrameWork::kBlinkLifecycle;
  switch (dirty_flag) {
    case 0:
      return FrameWork::kNoop;
    case 1:
      // Compositor-only signals update cc::Layer properties. No Rust layout
      // or Blink StyleEngine/LayoutNG invocation is needed for this frame.
      return FrameWork::kCompositorOnly;
    case 2:
      return FrameWork::kLayoutAndPaint;
    default:
      return FrameWork::kBlinkLifecycle;
  }
}

bool UiAiDocumentHost::LoadSitePolicyCache(uint64_t now_ms) {
  if (policy_cache_loaded_)
    return true;
  if (policy_cache_path_.empty() ||
      !base::PathExists(policy_cache_path_)) {
    policy_cache_loaded_ = true;
    return true;
  }
  std::string bytes;
  if (!base::ReadFileToString(policy_cache_path_, &bytes))
    return false;
  try {
    uiai::policy_cache_load(
        *engine_host_,
        rust::Slice<const uint8_t>(
            reinterpret_cast<const uint8_t*>(bytes.data()), bytes.size()),
        now_ms);
    policy_cache_loaded_ = true;
    return true;
  } catch (const rust::Error&) {
    return false;
  }
}

bool UiAiDocumentHost::SaveSitePolicyCache() const {
  if (policy_cache_path_.empty())
    return false;
  const rust::Vec<uint8_t> rust_bytes = uiai::policy_cache_encode(*engine_host_);
  const std::vector<uint8_t> bytes(rust_bytes.begin(), rust_bytes.end());
  if (!base::CreateDirectory(policy_cache_path_.DirName()))
    return false;
  return base::WriteFile(policy_cache_path_, bytes.data(),
                         static_cast<int>(bytes.size())) ==
         static_cast<int>(bytes.size());
}

bool UiAiDocumentHost::CompileNativeSource(
    const std::string& source,
    std::vector<uint8_t>* sgbin) const {
  if (!sgbin)
    return false;
  try {
    const rust::Vec<uint8_t> compiled =
        uiai::compile_native_source(rust::Str(source));
    sgbin->assign(compiled.begin(), compiled.end());
    return !sgbin->empty() && ValidateSgbin(*sgbin);
  } catch (const rust::Error&) {
    return false;
  }
}

bool UiAiDocumentHost::ValidateSgbin(
    base::span<const uint8_t> bytes) const {
  return uiai::validate_sgbin(
      rust::Slice<const uint8_t>(bytes.data(), bytes.size()));
}

base::FilePath UiAiDocumentHost::SnapshotPath(
    const std::string& partition_key,
    const std::string& pathname) const {
  const std::string identity =
      partition_key + "\n" + NormalizePathname(pathname);
  return snapshot_directory_.AppendASCII(
      base::SHA256HashString(identity) + ".sgb");
}

bool UiAiDocumentHost::StorePostHydrationSnapshot(
    const std::string& partition_key,
    const std::string& pathname,
    base::span<const uint8_t> effective_sgbin,
    uint64_t created_at_ms,
    uint64_t scene_fingerprint) {
  rust::Vec<uint8_t> rust_snapshot;
  try {
    rust_snapshot = uiai::snapshot_sgbin(
        rust::Slice<const uint8_t>(
            effective_sgbin.data(), effective_sgbin.size()));
  } catch (const rust::Error&) {
    return false;
  }
  const std::vector<uint8_t> snapshot(rust_snapshot.begin(), rust_snapshot.end());
  if (snapshot.empty() || !base::CreateDirectory(snapshot_directory_))
    return false;

  const std::string normalized_path = NormalizePathname(pathname);
  const base::FilePath path = SnapshotPath(partition_key, normalized_path);
  if (base::WriteFile(path, snapshot.data(),
                      static_cast<int>(snapshot.size())) !=
      static_cast<int>(snapshot.size())) {
    return false;
  }

  uiai::cache_hydrated_snapshot(
      *engine_host_, rust::Str(partition_key), rust::Str(normalized_path),
      rust::Slice<const uint8_t>(snapshot.data(), snapshot.size()),
      created_at_ms, scene_fingerprint);
  return true;
}

bool UiAiDocumentHost::SnapshotHydratedSceneIfReady(
    const std::string& document_token,
    const std::string& partition_key,
    const std::string& pathname,
    base::span<const uint8_t> effective_sgbin,
    uint64_t now_ms,
    uint64_t scene_fingerprint) {
  if (!IsHydrationReady(document_token, scene_fingerprint, now_ms))
    return false;
  return StorePostHydrationSnapshot(
      partition_key, pathname, effective_sgbin, now_ms, scene_fingerprint);
}

bool UiAiDocumentHost::MapPostHydrationSnapshot(
    const std::string& partition_key,
    const std::string& pathname) {
  // Never leave the previous document's App Shell mapped after a failed lookup.
  mapped_snapshot_.reset();
  auto mapping = std::make_unique<base::MemoryMappedFile>();
  if (!mapping->Initialize(SnapshotPath(partition_key, pathname)))
    return false;
  if (mapping->length() < 32)
    return false;
  const auto bytes = base::span<const uint8_t>(
      static_cast<const uint8_t*>(mapping->data()), mapping->length());
  if (bytes[0] != 'S' || bytes[1] != 'G' ||
      bytes[2] != 'B' || bytes[3] != '1' ||
      !ValidateSgbin(bytes)) {
    return false;
  }
  mapped_snapshot_ = std::move(mapping);
  return true;
}

base::span<const uint8_t> UiAiDocumentHost::mapped_snapshot() const {
  if (!mapped_snapshot_)
    return {};
  return base::span<const uint8_t>(
      static_cast<const uint8_t*>(mapped_snapshot_->data()),
      mapped_snapshot_->length());
}

bool UiAiDocumentHost::IsHydrationReady(
    const std::string& document_token,
    uint64_t fingerprint,
    uint64_t now_ms) {
  return uiai::observe_hydration_tree(
      *engine_host_, rust::Str(document_token), fingerprint, now_ms);
}

void UiAiDocumentHost::NotifyRequestIdle(
    const std::string& document_token) {
  uiai::observe_request_idle(*engine_host_, rust::Str(document_token));
}

bool UiAiDocumentHost::IsHydrated(
    const std::string& document_token,
    uint64_t now_ms) const {
  return uiai::is_hydrated(
      *engine_host_, rust::Str(document_token), now_ms);
}

bool UiAiDocumentHost::BuildPaintBuffers(
    base::span<const uint8_t> effective_sgbin,
    float viewport_width,
    float viewport_height,
    std::vector<uint8_t>* op_bytes,
    std::vector<uint8_t>* data_bytes) {
  if (!op_bytes || !data_bytes)
    return false;
  ++layout_invocations_;
  try {
    const uiai::PaintBuffers buffers = uiai::emit_paint(
        rust::Slice<const uint8_t>(
            effective_sgbin.data(), effective_sgbin.size()),
        viewport_width, viewport_height);
    op_bytes->assign(buffers.ops.begin(), buffers.ops.end());
    data_bytes->assign(buffers.data.begin(), buffers.data.end());
    return buffers.record_size == UiaiPaintController::kPaintOpRecordSize &&
           op_bytes->size() % UiaiPaintController::kPaintOpRecordSize == 0;
  } catch (const rust::Error&) {
    return false;
  }
}

bool UiAiDocumentHost::PrepareFrame(
    const std::string& document_token,
    base::span<const uint8_t> effective_sgbin,
    float viewport_width,
    float viewport_height,
    std::vector<uint8_t>* op_bytes,
    std::vector<uint8_t>* data_bytes) {
  if (!op_bytes || !data_bytes ||
      mode_ != DocumentMode::kSgbinFastPath) {
    return false;
  }
  try {
    const uiai::PaintBuffers buffers = uiai::prepare_frame(
        *engine_host_, rust::Str(document_token),
        rust::Slice<const uint8_t>(
            effective_sgbin.data(), effective_sgbin.size()),
        viewport_width, viewport_height);
    op_bytes->assign(buffers.ops.begin(), buffers.ops.end());
    data_bytes->assign(buffers.data.begin(), buffers.data.end());
    if (buffers.record_size != UiaiPaintController::kPaintOpRecordSize ||
        op_bytes->size() % UiaiPaintController::kPaintOpRecordSize != 0) {
      return false;
    }
    ++layout_invocations_;
    return true;
  } catch (const rust::Error&) {
    return false;
  }
}

bool UiAiDocumentHost::PrepareFrameFromMappedSnapshot(
    const std::string& document_token,
    float viewport_width,
    float viewport_height,
    std::vector<uint8_t>* op_bytes,
    std::vector<uint8_t>* data_bytes) {
  const base::span<const uint8_t> snapshot = mapped_snapshot();
  if (snapshot.empty())
    return false;
  return PrepareFrame(document_token, snapshot, viewport_width,
                      viewport_height, op_bytes, data_bytes);
}

bool UiAiDocumentHost::UpdateCompositorOnly(
    const std::string& document_token,
    base::span<const uiai::SignalOverride> signal_overrides,
    base::span<const scoped_refptr<cc::Layer>> node_layers) {
  if (mode_ != DocumentMode::kSgbinFastPath)
    return false;
  try {
    const uiai::PaintBuffers buffers = uiai::emit_compositor_update(
        *engine_host_, rust::Str(document_token),
        rust::Slice<const uiai::SignalOverride>(
            signal_overrides.data(), signal_overrides.size()));
    if (buffers.record_size != UiaiPaintController::kPaintOpRecordSize ||
        buffers.ops.size() % UiaiPaintController::kPaintOpRecordSize != 0) {
      return false;
    }
    return paint_controller_.ApplyCompositorOnly(buffers.ops, node_layers);
  } catch (const rust::Error&) {
    return false;
  }
}

bool UiAiDocumentHost::ApplyCompositorOnly(
    base::span<const uint8_t> op_bytes,
    base::span<const scoped_refptr<cc::Layer>> node_layers) const {
  if (mode_ != DocumentMode::kSgbinFastPath)
    return false;
  return paint_controller_.ApplyCompositorOnly(op_bytes, node_layers);
}

std::vector<uint8_t> UiAiDocumentHost::RenderToSkPdf(
    base::span<const uint8_t> effective_sgbin,
    float page_width_pt,
    float page_height_pt) {
  if (!std::isfinite(page_width_pt) || !std::isfinite(page_height_pt) ||
      page_width_pt <= 0.0f || page_height_pt <= 0.0f) {
    return {};
  }

  constexpr float kCssPixelsPerPoint = 96.0f / 72.0f;
  // Leave the document's vertical extent unconstrained (within the layout
  // engine's finite limit); the root LayoutBox determines PDF page count.
  constexpr float kMaximumDocumentHeightCssPx = 16'777'216.0f;
  try {
    const uiai::PaintBuffers buffers = uiai::emit_paint(
        rust::Slice<const uint8_t>(
            effective_sgbin.data(), effective_sgbin.size()),
        page_width_pt * kCssPixelsPerPoint,
        kMaximumDocumentHeightCssPx);
    if (buffers.record_size != UiaiPaintController::kPaintOpRecordSize ||
        buffers.ops.size() % UiaiPaintController::kPaintOpRecordSize != 0 ||
        !std::isfinite(buffers.content_height) ||
        buffers.content_height < 0.0f) {
      return {};
    }
    ++layout_invocations_;
    return paint_controller_.RenderToSkPdf(
        buffers.ops, buffers.data, page_width_pt, page_height_pt,
        buffers.content_height);
  } catch (const rust::Error&) {
    return {};
  }
}

}  // namespace uiai
