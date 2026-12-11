// Copyright 2026
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#ifndef THIRD_PARTY_UIAI_ENGINE_UIAI_COMPOSITOR_LAYER_H_
#define THIRD_PARTY_UIAI_ENGINE_UIAI_COMPOSITOR_LAYER_H_

#include <cstdint>

#include "base/containers/span.h"
#include "cc/layers/content_layer_client.h"
#include "cc/layers/picture_layer.h"
#include "cc/paint/paint_image.h"
#include "third_party/uiai_engine/uiai_paint_controller.h"
#include "ui/gfx/geometry/size.h"

namespace uiai {

// Bridges the existing Skia replay backend to Chromium's cc display-list
// pipeline. The raster image is immutable for a committed frame; a failed
// replay leaves the last frame untouched and lets the caller retain Blink.
class UiAiCompositorLayer final : public cc::ContentLayerClient {
 public:
  UiAiCompositorLayer();
  ~UiAiCompositorLayer() override;

  UiAiCompositorLayer(const UiAiCompositorLayer&) = delete;
  UiAiCompositorLayer& operator=(const UiAiCompositorLayer&) = delete;

  bool UpdateFrame(base::span<const uint8_t> op_bytes,
                   base::span<const uint8_t> data,
                   float content_width_css_px,
                   float content_height_css_px,
                   float device_scale_factor,
                   uint64_t paint_generation,
                   const UiaiPaintController::ImageResolver& image_resolver =
                       UiaiPaintController::ImageResolver());

  void ClearFrame();

  scoped_refptr<cc::PictureLayer> layer() const { return layer_; }
  bool has_frame() const { return has_frame_; }
  uint64_t paint_generation() const { return paint_generation_; }
  float device_scale_factor() const { return device_scale_factor_; }

  scoped_refptr<cc::DisplayItemList> PaintContentsToDisplayList() override;
  bool FillsBoundsCompletely() const override { return false; }

 private:
  UiaiPaintController paint_controller_;
  cc::PaintImage image_;
  scoped_refptr<cc::PictureLayer> layer_;
  gfx::Size layer_bounds_;
  gfx::Size image_pixel_size_;
  uint64_t paint_generation_ = 0;
  float device_scale_factor_ = 0.0f;
  bool has_frame_ = false;
};

}  // namespace uiai

#endif  // THIRD_PARTY_UIAI_ENGINE_UIAI_COMPOSITOR_LAYER_H_
