// Copyright 2026
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#ifndef THIRD_PARTY_UIAI_ENGINE_UIAI_PAINT_CONTROLLER_H_
#define THIRD_PARTY_UIAI_ENGINE_UIAI_PAINT_CONTROLLER_H_

#include <cstdint>
#include <string>
#include <vector>

#include "base/containers/span.h"
#include "base/functional/callback.h"
#include "base/memory/scoped_refptr.h"
#include "cc/layers/layer.h"
#include "third_party/skia/include/core/SkCanvas.h"
#include "third_party/skia/include/core/SkImage.h"

class SkData;

namespace uiai {

class UiaiPaintController final {
 public:
  using ImageResolver =
      base::RepeatingCallback<sk_sp<SkImage>(const std::string& source)>;

  static constexpr size_t kPaintOpRecordSize = 100;

  // Replays the fixed-width little-endian PaintOp stream. Text is shaped by
  // SkParagraph (HarfBuzz-backed in Chromium's Skia build); images are resolved
  // through the current storage/network partition's image provider.
  bool Replay(base::span<const uint8_t> op_bytes,
              base::span<const uint8_t> data,
              SkCanvas* canvas,
              const ImageResolver& image_resolver = ImageResolver(),
              bool require_complete_output = false) const;

  // Updates only existing cc::Layer properties for compositor-safe PaintOps.
  // The caller supplies node-index -> layer mapping built with the last
  // LayoutRequired frame. This deliberately does not trigger layout.
  bool ApplyCompositorOnly(
      base::span<const uint8_t> op_bytes,
      base::span<const scoped_refptr<cc::Layer>> node_layers) const;

  // Exports the same operation stream to a native multi-page PDF. The
  // PaintOps are laid out once in CSS px; content_height_css_px determines the
  // number of page-height clips/translations applied while replaying the same
  // immutable stream on each PDF page.
  std::vector<uint8_t> RenderToSkPdf(
      base::span<const uint8_t> op_bytes,
      base::span<const uint8_t> data,
      float page_width_pt,
      float page_height_pt,
      float content_height_css_px = 0.0f,
      const ImageResolver& image_resolver = ImageResolver()) const;
};

}  // namespace uiai

#endif  // THIRD_PARTY_UIAI_ENGINE_UIAI_PAINT_CONTROLLER_H_
