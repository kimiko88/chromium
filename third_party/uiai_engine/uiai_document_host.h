// Copyright 2026
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#ifndef THIRD_PARTY_UIAI_ENGINE_UIAI_DOCUMENT_HOST_H_
#define THIRD_PARTY_UIAI_ENGINE_UIAI_DOCUMENT_HOST_H_

#include <cstdint>
#include <memory>
#include <string>
#include <vector>

#include "base/containers/span.h"
#include "base/files/file_path.h"
#include "base/files/memory_mapped_file.h"
#include "base/functional/callback.h"
#include "third_party/uiai_engine/src/chromium_bridge.rs.h"
#include "third_party/uiai_engine/uiai_paint_controller.h"

namespace uiai {

enum class DocumentMode : uint8_t {
  kProbing = 0,
  kSgbinFastPath = 1,
  kBlinkFallback = 2,
};

enum class FrameWork : uint8_t {
  kNoop = 0,
  kCompositorOnly = 1,
  kLayoutAndPaint = 2,
  kBlinkLifecycle = 3,
};

// Browser-side owner of the per-document speculative UI-AI mode, policy cache,
// hydrated snapshot cache and native PaintOp consumer. The renderer calls
// ShouldSkipBlinkLifecycle() before entering StyleEngine/LayoutNG/Paint.
class UiAiDocumentHost final {
 public:
  using RuntimeDeoptCallback =
      base::RepeatingCallback<void(const std::string& preserved_state_json)>;

  UiAiDocumentHost(base::FilePath policy_cache_path,
                   base::FilePath snapshot_directory);
  ~UiAiDocumentHost();

  UiAiDocumentHost(const UiAiDocumentHost&) = delete;
  UiAiDocumentHost& operator=(const UiAiDocumentHost&) = delete;

  DocumentMode DecideNavigation(const std::string& document_token,
                                const std::string& mime,
                                const std::string& origin,
                                const std::string& pathname,
                                bool enable_uiai_engine,
                                int32_t force_deopt_count,
                                uint64_t now_ms);

  // Navigation fast path: after policy admission, map a hydrated App Shell
  // snapshot for this storage partition/path. The caller can paint it before
  // starting the page's JS bundle and later submit the hydrated delta.
  DocumentMode DecideNavigationWithSnapshot(
      const std::string& document_token,
      const std::string& mime,
      const std::string& origin,
      const std::string& pathname,
      const std::string& partition_key,
      bool enable_uiai_engine,
      int32_t force_deopt_count,
      uint64_t now_ms,
      bool* snapshot_mapped);

  bool ObserveSharedFlags(const std::string& document_token,
                          base::span<const uint32_t> shared_flags,
                          uint64_t now_ms,
                          const std::string& preserved_state_json);

  void SetRuntimeDeoptCallback(RuntimeDeoptCallback callback);

  DocumentMode mode() const { return mode_; }
  bool ShouldSkipBlinkLifecycle() const {
    return mode_ == DocumentMode::kSgbinFastPath;
  }

  FrameWork ClassifyFrameWork(uint8_t dirty_flag) const;

  bool LoadSitePolicyCache(uint64_t now_ms);
  bool SaveSitePolicyCache() const;

  bool CompileNativeSource(const std::string& source,
                           std::vector<uint8_t>* sgbin) const;
  bool ValidateSgbin(base::span<const uint8_t> bytes) const;

  // Receives the flattened, effective SGBIN from the hybrid Rust runtime.
  // snapshot_sgbin validates and canonicalizes it before writing atomically.
  bool StorePostHydrationSnapshot(const std::string& partition_key,
                                  const std::string& pathname,
                                  base::span<const uint8_t> effective_sgbin,
                                  uint64_t created_at_ms,
                                  uint64_t scene_fingerprint);

  // The host checks the same 150 ms / requestIdleCallback hydration gate used
  // by the renderer before flattening and persisting the effective scene.
  bool SnapshotHydratedSceneIfReady(
      const std::string& document_token,
      const std::string& partition_key,
      const std::string& pathname,
      base::span<const uint8_t> effective_sgbin,
      uint64_t now_ms,
      uint64_t scene_fingerprint);

  bool MapPostHydrationSnapshot(const std::string& partition_key,
                                const std::string& pathname);
  base::span<const uint8_t> mapped_snapshot() const;

  bool IsHydrationReady(const std::string& document_token,
                        uint64_t fingerprint,
                        uint64_t now_ms);
  void NotifyRequestIdle(const std::string& document_token);
  bool IsHydrated(const std::string& document_token,
                  uint64_t now_ms) const;

  bool BuildPaintBuffers(base::span<const uint8_t> effective_sgbin,
                         float viewport_width,
                         float viewport_height,
                         std::vector<uint8_t>* op_bytes,
                         std::vector<uint8_t>* data_bytes);

  bool PrepareFrame(const std::string& document_token,
                    base::span<const uint8_t> effective_sgbin,
                    float viewport_width,
                    float viewport_height,
                    std::vector<uint8_t>* op_bytes,
                    std::vector<uint8_t>* data_bytes);

  // Paints the first App Shell frame directly from the read-only mmap instead
  // of copying the SGBIN into an intermediate vector before parsing it.
  bool PrepareFrameFromMappedSnapshot(
      const std::string& document_token,
      float viewport_width,
      float viewport_height,
      std::vector<uint8_t>* op_bytes,
      std::vector<uint8_t>* data_bytes);

  bool UpdateCompositorOnly(
      const std::string& document_token,
      base::span<const uiai::SignalOverride> signal_overrides,
      base::span<const scoped_refptr<cc::Layer>> node_layers);

  bool ApplyCompositorOnly(
      base::span<const uint8_t> op_bytes,
      base::span<const scoped_refptr<cc::Layer>> node_layers) const;

  uint64_t layout_invocations_for_testing() const {
    return layout_invocations_;
  }

  std::vector<uint8_t> RenderToSkPdf(
      base::span<const uint8_t> effective_sgbin,
      float page_width_pt,
      float page_height_pt);

 private:
  base::FilePath SnapshotPath(const std::string& partition_key,
                              const std::string& pathname) const;

  rust::Box<EngineHost> engine_host_;
  base::FilePath policy_cache_path_;
  base::FilePath snapshot_directory_;
  std::unique_ptr<base::MemoryMappedFile> mapped_snapshot_;
  RuntimeDeoptCallback runtime_deopt_callback_;
  UiaiPaintController paint_controller_;
  uint64_t layout_invocations_ = 0;
  bool policy_cache_loaded_ = false;
  DocumentMode mode_ = DocumentMode::kProbing;
};

}  // namespace uiai

#endif  // THIRD_PARTY_UIAI_ENGINE_UIAI_DOCUMENT_HOST_H_
