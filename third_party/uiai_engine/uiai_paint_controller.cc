// Copyright 2026
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "third_party/uiai_engine/uiai_paint_controller.h"

#include <algorithm>
#include <array>
#include <bit>
#include <cmath>
#include <cstring>
#include <memory>
#include <string>
#include <vector>

#include "modules/skparagraph/include/FontCollection.h"
#include "third_party/skia/include/docs/SkPDFDocument.h"
#include "modules/skparagraph/include/Paragraph.h"
#include "modules/skparagraph/include/ParagraphBuilder.h"
#include "modules/skparagraph/include/ParagraphStyle.h"
#include "modules/skparagraph/include/TextStyle.h"
#include "third_party/skia/include/core/SkColor.h"
#include "third_party/skia/include/core/SkDocument.h"
#include "third_party/skia/include/core/SkFontMgr.h"
#include "third_party/skia/include/core/SkFontStyle.h"
#include "third_party/skia/include/core/SkImageFilters.h"
#include "third_party/skia/include/core/SkMaskFilter.h"
#include "third_party/skia/include/core/SkPaint.h"
#include "third_party/skia/include/core/SkPath.h"
#include "third_party/skia/include/core/SkRRect.h"
#include "third_party/skia/include/core/SkRect.h"
#include "third_party/skia/include/core/SkStream.h"
#include "ui/gfx/geometry/transform.h"
#include "third_party/skia/include/effects/SkGradientShader.h"
#include "third_party/skia/include/utils/SkParsePath.h"

namespace uiai {
namespace {

uint16_t ReadU16(const uint8_t* bytes) {
  return static_cast<uint16_t>(bytes[0]) |
         (static_cast<uint16_t>(bytes[1]) << 8);
}

uint32_t ReadU32(const uint8_t* bytes) {
  return static_cast<uint32_t>(bytes[0]) |
         (static_cast<uint32_t>(bytes[1]) << 8) |
         (static_cast<uint32_t>(bytes[2]) << 16) |
         (static_cast<uint32_t>(bytes[3]) << 24);
}

float ReadF32(const uint8_t* bytes) {
  return std::bit_cast<float>(ReadU32(bytes));
}

struct DecodedOp {
  uint16_t opcode = 0;
  uint16_t flags = 0;
  uint32_t resource_id = 0;
  std::array<float, 4> bounds{};
  std::array<float, 16> values{};
  uint32_t color = 0;
  uint32_t data_offset = 0;
  uint32_t data_len = 0;
};

bool DecodeOp(base::span<const uint8_t> bytes, DecodedOp* out) {
  if (bytes.size() != UiaiPaintController::kPaintOpRecordSize)
    return false;
  out->opcode = ReadU16(bytes.data());
  out->flags = ReadU16(bytes.data() + 2);
  out->resource_id = ReadU32(bytes.data() + 4);
  size_t offset = 8;
  for (float& value : out->bounds) {
    value = ReadF32(bytes.data() + offset);
    offset += 4;
  }
  for (float& value : out->values) {
    value = ReadF32(bytes.data() + offset);
    offset += 4;
  }
  out->color = ReadU32(bytes.data() + offset);
  offset += 4;
  out->data_offset = ReadU32(bytes.data() + offset);
  offset += 4;
  out->data_len = ReadU32(bytes.data() + offset);
  for (float value : out->bounds) {
    if (!std::isfinite(value))
      return false;
  }
  for (float value : out->values) {
    if (!std::isfinite(value))
      return false;
  }
  return true;
}

SkRect ToRect(const DecodedOp& op) {
  return SkRect::MakeXYWH(op.bounds[0], op.bounds[1],
                          op.bounds[2], op.bounds[3]);
}

// PaintOp uses the same RGBA32 packing as the UI-AI parser and SGBIN:
// 0xRRGGBBAA. Skia's packed SkColor convention is ARGB, so reorder here.
SkColor ToSkColor(uint32_t color) {
  return SkColorSetARGB(color & 0xff,
                        (color >> 24) & 0xff,
                        (color >> 16) & 0xff,
                        (color >> 8) & 0xff);
}

std::string Payload(base::span<const uint8_t> data, const DecodedOp& op) {
  const size_t start = op.data_offset;
  const size_t length = op.data_len;
  if (start > data.size() || length > data.size() - start)
    return {};
  return std::string(reinterpret_cast<const char*>(data.data() + start),
                      length);
}

// Each push opcode must be matched by its own pop opcode. Treating every pop
// as a generic canvas restore can silently accept a corrupt/mis-nested stream.
class CanvasStateStack final {
 public:
  explicit CanvasStateStack(SkCanvas* canvas) : canvas_(canvas) {}
  CanvasStateStack(const CanvasStateStack&) = delete;
  CanvasStateStack& operator=(const CanvasStateStack&) = delete;

  ~CanvasStateStack() {
    while (!stack_.empty()) {
      canvas_->restore();
      stack_.pop_back();
    }
  }

  void Push(uint16_t matching_pop_opcode) {
    stack_.push_back(matching_pop_opcode);
  }

  bool Pop(uint16_t pop_opcode) {
    if (stack_.empty() || stack_.back() != pop_opcode)
      return false;
    stack_.pop_back();
    canvas_->restore();
    return true;
  }

  bool empty() const { return stack_.empty(); }

 private:
  SkCanvas* canvas_;
  std::vector<uint16_t> stack_;
};

bool ShapeAndDrawText(SkCanvas* canvas,
                      const DecodedOp& op,
                      const std::string& text,
                      bool require_complete_output) {
  if (text.empty())
    return true;

  const bool valid_font_size =
      op.values[0] > 0.0f && std::isfinite(op.values[0]);
  const bool valid_font_weight =
      op.values[1] > 0.0f && op.values[1] <= 1000.0f &&
      std::isfinite(op.values[1]);
  const bool valid_max_lines =
      op.values[2] == 0.0f ||
      (op.values[2] >= 1.0f &&
       std::floor(op.values[2]) == op.values[2]);
  const bool valid_text_style =
      op.flags <= 3 && valid_font_size && valid_font_weight &&
      valid_max_lines;
  if (require_complete_output && !valid_text_style)
    return false;

  auto font_collection = sk_make_sp<skia::textlayout::FontCollection>();
  font_collection->setDefaultFontManager(SkFontMgr::RefDefault());

  skia::textlayout::ParagraphStyle paragraph_style;
  switch (op.flags <= 3 ? op.flags : 0) {
    case 1:
      paragraph_style.setTextAlign(skia::textlayout::TextAlign::kCenter);
      break;
    case 2:
      paragraph_style.setTextAlign(skia::textlayout::TextAlign::kEnd);
      break;
    case 3:
      paragraph_style.setTextAlign(skia::textlayout::TextAlign::kJustify);
      break;
    default:
      paragraph_style.setTextAlign(skia::textlayout::TextAlign::kStart);
      break;
  }
  if (valid_max_lines && op.values[2] > 0.0f)
    paragraph_style.setMaxLines(static_cast<size_t>(op.values[2]));

  std::unique_ptr<skia::textlayout::ParagraphBuilder> builder =
      skia::textlayout::ParagraphBuilder::make(paragraph_style,
                                               font_collection);
  if (!builder)
    return false;
  skia::textlayout::TextStyle text_style;
  text_style.setFontSize(valid_font_size ? op.values[0] : 16.0f);
  const int font_weight = valid_font_weight
      ? static_cast<int>(std::lround(op.values[1]))
      : SkFontStyle::kNormal_Weight;
  text_style.setFontStyle(SkFontStyle(
      font_weight, SkFontStyle::kNormal_Width,
      SkFontStyle::kUpright_Slant));
  text_style.setColor(ToSkColor(op.color));
  builder->pushStyle(text_style);
  builder->addText(text.data(), text.size());
  builder->pop();

  std::unique_ptr<skia::textlayout::Paragraph> paragraph = builder->Build();
  if (!paragraph)
    return false;
  paragraph->layout(std::max(0.0f, op.bounds[2]));
  paragraph->paint(canvas, op.bounds[0], op.bounds[1]);
  return true;
}

}  // namespace

bool UiaiPaintController::Replay(
    base::span<const uint8_t> op_bytes,
    base::span<const uint8_t> data,
    SkCanvas* canvas,
    const ImageResolver& image_resolver,
    bool require_complete_output) const {
  if (!canvas || op_bytes.size() % kPaintOpRecordSize != 0)
    return false;

  CanvasStateStack state_stack(canvas);
  const size_t operation_count = op_bytes.size() / kPaintOpRecordSize;
  for (size_t index = 0; index < operation_count; ++index) {
    const auto record = op_bytes.subspan(index * kPaintOpRecordSize,
                                          kPaintOpRecordSize);
    DecodedOp op;
    if (!DecodeOp(record, &op))
      return false;
    if (op.data_offset > data.size() ||
        op.data_len > data.size() - op.data_offset) {
      return false;
    }
    const SkRect bounds = ToRect(op);
    SkPaint paint;
    paint.setAntiAlias(true);
    paint.setColor(ToSkColor(op.color));

    switch (op.opcode) {
      case 1:  // DrawRect
        canvas->drawRect(bounds, paint);
        break;
      case 2: {  // DrawRoundedRect
        const float radius = std::max(0.0f, op.values[0]);
        canvas->drawRRect(SkRRect::MakeRectXY(bounds, radius, radius), paint);
        break;
      }
      case 3: {  // DrawLinearGradient
        const SkPoint points[] = {
            {op.values[0], op.values[1]},
            {op.values[2], op.values[3]},
        };
        const SkColor colors[] = {
            ToSkColor(op.color), ToSkColor(op.resource_id),
        };
        paint.setShader(SkGradientShader::MakeLinear(
            points, colors, nullptr, 2, SkTileMode::kClamp));
        canvas->drawRect(bounds, paint);
        break;
      }
      case 4: {  // DrawDropShadow
        // CSS shadow strings are retained in the data arena but are not yet
        // parsed into offsets, spread and color. The strict compositor path
        // must not silently replace them with a generic blur rectangle.
        if (require_complete_output &&
            (op.data_len != 0 || op.values[3] != 0.0f)) {
          return false;
        }
        const float blur = std::max(0.0f, op.values[2]);
        paint.setMaskFilter(SkMaskFilter::MakeBlur(
            SkBlurStyle::kNormal, blur));
        canvas->drawRect(bounds.makeOffset(op.values[0], op.values[1]), paint);
        break;
      }
      case 5: {  // DrawPath (SVG path data supplied by the Rust arena)
        const std::string path_data = Payload(data, op);
        SkPath path;
        if (!SkParsePath::FromSVGString(path_data.c_str(), &path))
          return false;
        canvas->save();
        canvas->translate(op.bounds[0], op.bounds[1]);
        canvas->scale(op.bounds[2], op.bounds[3]);
        canvas->drawPath(path, paint);
        canvas->restore();
        break;
      }
      case 6:  // DrawTextRun; SkParagraph performs shaping and line breaking.
        if (!ShapeAndDrawText(canvas, op, Payload(data, op),
                              require_complete_output)) {
          return false;
        }
        break;
      case 7: {  // DrawImage
        if (!image_resolver) {
          if (require_complete_output)
            return false;
          break;
        }
        sk_sp<SkImage> image = image_resolver.Run(Payload(data, op));
        if (!image) {
          if (require_complete_output)
            return false;
          break;
        }
        canvas->drawImageRect(image, bounds, SkSamplingOptions(), &paint);
        break;
      }
      case 8: {  // PushLayer
        // PaintOp v1 carries z for the future sibling-order compositor, but
        // this SkCanvas replay preserves tree order only.
        if (require_complete_output && op.values[0] != 0.0f)
          return false;
        paint.setAlphaf(std::clamp(op.values[1], 0.0f, 1.0f));
        canvas->saveLayer(&bounds, &paint);
        state_stack.Push(/*matching PopLayer=*/9);
        break;
      }
      case 9:  // PopLayer
      case 11: // PopTransform
      case 13: // PopClip
        if (!state_stack.Pop(op.opcode))
          return false;
        break;
      case 10: {  // PushTransform; UI-AI matrices are affine in the 2D plane.
        SkMatrix matrix;
        matrix.setAll(op.values[0], op.values[4], op.values[12],
                      op.values[1], op.values[5], op.values[13],
                      0.0f,          0.0f,          1.0f);
        canvas->save();
        state_stack.Push(/*matching PopTransform=*/11);
        canvas->concat(matrix);
        break;
      }
      case 12: {  // PushClip
        canvas->save();
        state_stack.Push(/*matching PopClip=*/13);
        const float radius = std::max(0.0f, op.values[0]);
        if (radius > 0.0f) {
          canvas->clipRRect(SkRRect::MakeRectXY(bounds, radius, radius));
        } else {
          canvas->clipRect(bounds);
        }
        break;
      }
      case 14: {  // BackdropBlur requires a compositor render surface.
        if (require_complete_output)
          return false;
        break;
      }
      default:
        return false;
    }
  }

  return state_stack.empty();
}

bool UiaiPaintController::ApplyCompositorOnly(
    base::span<const uint8_t> op_bytes,
    base::span<const scoped_refptr<cc::Layer>> node_layers) const {
  if (op_bytes.size() % kPaintOpRecordSize != 0)
    return false;

  const size_t count = op_bytes.size() / kPaintOpRecordSize;
  for (size_t index = 0; index < count; ++index) {
    DecodedOp op;
    if (!DecodeOp(op_bytes.subspan(index * kPaintOpRecordSize,
                                   kPaintOpRecordSize),
                  &op)) {
      return false;
    }
    if (op.opcode != 1 && op.opcode != 2 &&
        op.opcode != 8 && op.opcode != 10) {
      continue;
    }
    if (op.resource_id >= node_layers.size() ||
        !node_layers[op.resource_id]) {
      return false;
    }

    cc::Layer* layer = node_layers[op.resource_id].get();
    switch (op.opcode) {
      case 1:  // solid background/color
      case 2:
        layer->SetBackgroundColor(SkColor4f::FromColor(ToSkColor(op.color)));
        break;
      case 8:  // layer opacity/z
        layer->SetOpacity(std::clamp(op.values[1], 0.0f, 1.0f));
        break;
      case 10: {  // transform
        const gfx::Transform transform = gfx::Transform::RowMajor(
            op.values[0], op.values[4], op.values[8], op.values[12],
            op.values[1], op.values[5], op.values[9], op.values[13],
            op.values[2], op.values[6], op.values[10], op.values[14],
            op.values[3], op.values[7], op.values[11], op.values[15]);
        layer->SetTransform(transform);
        break;
      }
      default:
        // Layout, clipping and effect operations are consumed by the paint
        // replay path. They are not safe to silently treat as layer metadata.
        break;
    }
  }
  return true;
}

std::vector<uint8_t> UiaiPaintController::RenderToSkPdf(
    base::span<const uint8_t> op_bytes,
    base::span<const uint8_t> data,
    float page_width_pt,
    float page_height_pt,
    float content_height_css_px,
    const ImageResolver& image_resolver) const {
  if (!std::isfinite(page_width_pt) || !std::isfinite(page_height_pt) ||
      !std::isfinite(content_height_css_px) ||
      page_width_pt <= 0.0f || page_height_pt <= 0.0f ||
      content_height_css_px < 0.0f ||
      op_bytes.size() % kPaintOpRecordSize != 0) {
    return {};
  }

  // PaintOp geometry is CSS px (96 dpi); PDF page geometry is points (72 dpi).
  constexpr float kPointsPerCssPixel = 72.0f / 96.0f;
  constexpr float kCssPixelsPerPoint = 96.0f / 72.0f;
  constexpr size_t kMaximumPdfPages = 4096;
  const float page_width_css_px = page_width_pt * kCssPixelsPerPoint;
  const float page_height_css_px = page_height_pt * kCssPixelsPerPoint;
  if (!std::isfinite(page_width_css_px) ||
      !std::isfinite(page_height_css_px) ||
      page_width_css_px <= 0.0f || page_height_css_px <= 0.0f) {
    return {};
  }
  const double requested_pages =
      std::ceil(static_cast<double>(content_height_css_px) /
                static_cast<double>(page_height_css_px));
  if (!std::isfinite(requested_pages) ||
      requested_pages > static_cast<double>(kMaximumPdfPages)) {
    return {};
  }
  const size_t page_count = std::max<size_t>(
      1, static_cast<size_t>(std::max(1.0, requested_pages)));

  SkDynamicMemoryWStream stream;
  std::unique_ptr<SkDocument> document = SkPDF::MakeDocument(&stream);
  if (!document)
    return {};

  // The scene is laid out once by compute_layout_hybrid. Every PDF page
  // replays the same immutable PaintOp stream with a page-height offset and a
  // page clip; text has already been shaped and is never reflowed per page.
  for (size_t page_index = 0; page_index < page_count; ++page_index) {
    SkCanvas* canvas = document->beginPage(page_width_pt, page_height_pt);
    if (!canvas) {
      document->close();
      return {};
    }

    canvas->save();
    canvas->scale(kPointsPerCssPixel, kPointsPerCssPixel);
    canvas->clipRect(SkRect::MakeWH(page_width_css_px, page_height_css_px));
    canvas->translate(
        0.0f, -static_cast<float>(page_index) * page_height_css_px);
    const bool replayed = Replay(op_bytes, data, canvas, image_resolver);
    canvas->restore();

    if (!replayed) {
      document->close();
      return {};
    }
    document->endPage();
  }

  document->close();
  sk_sp<SkData> pdf = stream.detachAsData();
  if (!pdf || pdf->size() == 0)
    return {};
  const auto* begin = static_cast<const uint8_t*>(pdf->data());
  return std::vector<uint8_t>(begin, begin + pdf->size());
}

}  // namespace uiai
