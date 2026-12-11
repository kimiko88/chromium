// Copyright 2026
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "third_party/uiai_engine/uiai_compositor_layer.h"

#include <cmath>
#include <limits>
#include <utility>

#include "base/memory/ref_counted.h"
#include "cc/paint/display_item_list.h"
#include "cc/paint/paint_op.h"
#include "cc/paint/record_paint_canvas.h"
#include "third_party/skia/include/core/SkBitmap.h"
#include "third_party/skia/include/core/SkCanvas.h"
#include "third_party/skia/include/core/SkImageInfo.h"
#include "third_party/skia/include/core/SkSurface.h"

namespace uiai {
namespace {

constexpr int kMaximumRasterDimension = 8192;
constexpr uint64_t kMaximumRasterPixels = 16u * 1024u * 1024u;

bool ToRasterDimensions(float content_width,
                        float content_height,
                        float device_scale_factor,
                        gfx::Size* layer_bounds,
                        gfx::Size* pixel_size) {
  if (!std::isfinite(content_width) || !std::isfinite(content_height) ||
      !std::isfinite(device_scale_factor) || content_width <= 0.0f ||
      content_height <= 0.0f || device_scale_factor <= 0.0f ||
      device_scale_factor > 4.0f || content_width > kMaximumRasterDimension ||
      content_height > kMaximumRasterDimension) {
    return false;
  }

  const double css_width = std::ceil(static_cast<double>(content_width));
  const double css_height = std::ceil(static_cast<double>(content_height));
  const double raster_width =
      std::ceil(static_cast<double>(content_width) * device_scale_factor);
  const double raster_height =
      std::ceil(static_cast<double>(content_height) * device_scale_factor);
  if (css_width < 1.0 || css_height < 1.0 || raster_width < 1.0 ||
      raster_height < 1.0 || raster_width > kMaximumRasterDimension ||
      raster_height > kMaximumRasterDimension ||
      raster_width * raster_height > kMaximumRasterPixels) {
    return false;
  }

  *layer_bounds = gfx::Size(static_cast<int>(css_width),
                            static_cast<int>(css_height));
  *pixel_size = gfx::Size(static_cast<int>(raster_width),
                          static_cast<int>(raster_height));
  return true;
}

}  // namespace

UiAiCompositorLayer::UiAiCompositorLayer()
    : layer_(cc::PictureLayer::Create(this)) {
  layer_->SetIsDrawable(true);
  layer_->SetContentsOpaque(false);
  layer_->SetMasksToBounds(true);
  // This layer is the authoritative UI-AI replacement for its bounds, not a
  // translucent decoration over Blink's copy of the same pixels.
  layer_->SetBlendMode(SkBlendMode::kSrc);
  layer_->SetHitTestable(false);
}

UiAiCompositorLayer::~UiAiCompositorLayer() {
  if (layer_) {
    layer_->RemoveFromParent();
    layer_->ClearClient();
  }
}

bool UiAiCompositorLayer::UpdateFrame(
    base::span<const uint8_t> op_bytes,
    base::span<const uint8_t> data,
    float content_width_css_px,
    float content_height_css_px,
    float device_scale_factor,
    uint64_t paint_generation,
    const UiaiPaintController::ImageResolver& image_resolver) {
  gfx::Size next_layer_bounds;
  gfx::Size next_pixel_size;
  if (op_bytes.empty() ||
      op_bytes.size() % UiaiPaintController::kPaintOpRecordSize != 0 ||
      !ToRasterDimensions(content_width_css_px, content_height_css_px,
                          device_scale_factor, &next_layer_bounds,
                          &next_pixel_size)) {
    return false;
  }

  // A committed generation is immutable. Reuse its Skia image when neither
  // the content nor its raster scale changed; Blink may run many lifecycle
  // updates without producing a new UI-AI scene.
  if (has_frame_ && paint_generation_ == paint_generation &&
      device_scale_factor_ == device_scale_factor &&
      layer_bounds_ == next_layer_bounds &&
      image_pixel_size_ == next_pixel_size) {
    return true;
  }

  sk_sp<SkSurface> surface = SkSurface::MakeRasterN32Premul(
      next_pixel_size.width(), next_pixel_size.height());
  if (!surface)
    return false;

  SkCanvas* canvas = surface->getCanvas();
  canvas->clear(SK_ColorTRANSPARENT);
  canvas->save();
  canvas->scale(device_scale_factor, device_scale_factor);
  const bool replayed = paint_controller_.Replay(
      op_bytes, data, canvas, image_resolver,
      /*require_complete_output=*/true);
  canvas->restore();
  if (!replayed)
    return false;

  SkBitmap bitmap;
  const SkImageInfo image_info =
      SkImageInfo::MakeN32Premul(next_pixel_size.width(),
                                 next_pixel_size.height());
  if (!bitmap.tryAllocPixels(image_info) ||
      !surface->readPixels(bitmap.pixmap(), 0, 0)) {
    return false;
  }
  bitmap.setImmutable();

  cc::PaintImage next_image = cc::PaintImage::CreateFromBitmap(
      std::move(bitmap));

  // Publish only after the complete stream has replayed and the immutable
  // image is ready. This prevents a malformed frame from replacing good
  // compositor content with a partially rendered surface.
  image_ = std::move(next_image);
  layer_bounds_ = next_layer_bounds;
  image_pixel_size_ = next_pixel_size;
  paint_generation_ = paint_generation;
  device_scale_factor_ = device_scale_factor;
  has_frame_ = true;

  layer_->SetBounds(layer_bounds_);
  layer_->SetIsDrawable(true);
  layer_->SetNeedsDisplay();
  return true;
}

void UiAiCompositorLayer::ClearFrame() {
  has_frame_ = false;
  image_ = cc::PaintImage();
  image_pixel_size_ = gfx::Size();
  layer_bounds_ = gfx::Size();
  paint_generation_ = 0;
  device_scale_factor_ = 0.0f;
  layer_->SetBounds(layer_bounds_);
  layer_->SetNeedsDisplay();
}

scoped_refptr<cc::DisplayItemList>
UiAiCompositorLayer::PaintContentsToDisplayList() {
  auto display_list = base::MakeRefCounted<cc::DisplayItemList>();
  display_list->StartPaint();

  if (has_frame_ && !image_pixel_size_.IsEmpty() &&
      !layer_bounds_.IsEmpty()) {
    cc::RecordPaintCanvas recording;
    const SkRect source = SkRect::MakeIWH(image_pixel_size_.width(),
                                           image_pixel_size_.height());
    const SkRect destination =
        SkRect::MakeWH(layer_bounds_.width(), layer_bounds_.height());
    recording.drawImageRect(image_, source, destination, SkSamplingOptions(),
                            nullptr, SkCanvas::kStrict_SrcRectConstraint);
    cc::PaintRecord record = recording.ReleaseAsRecord();
    if (!record.empty())
      display_list->push<cc::DrawRecordOp>(std::move(record));
  }

  display_list->EndPaintOfUnpaired(gfx::Rect(layer_bounds_));
  display_list->Finalize();
  return display_list;
}

}  // namespace uiai
