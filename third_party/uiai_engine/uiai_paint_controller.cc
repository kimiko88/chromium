std::vector<uint8_t> UiaiPaintController::RenderToSkPdf(
    base::span<const uint8_t> op_bytes,
    base::span<const uint8_t> data,
    float page_width_pt,
    float page_height_pt,
    const ImageResolver& image_resolver) const {
  if (!std::isfinite(page_width_pt) || !std::isfinite(page_height_pt) ||
      page_width_pt <= 0.0f || page_height_pt <= 0.0f) {
    return {};
  }

  SkDynamicMemoryWStream stream;
  std::unique_ptr<SkDocument> document = SkPDF::MakeDocument(&stream);
  if (!document)
    return {};

  SkCanvas* canvas = document->beginPage(page_width_pt, page_height_pt);
  if (!canvas)
    return {};
  // PaintOp geometry is in CSS px (96 dpi); PDF page dimensions are points
  // (72 dpi). Keep layout coordinates in CSS px and apply the unit conversion
  // once at the output canvas boundary.
  constexpr float kPointsPerCssPixel = 72.0f / 96.0f;
  canvas->scale(kPointsPerCssPixel, kPointsPerCssPixel);
  if (!Replay(op_bytes, data, canvas, image_resolver)) {
    document->close();
    return {};
  }
  document->endPage();
  document->close();

  sk_sp<SkData> pdf = stream.detachAsData();
  if (!pdf || pdf->size() == 0)
    return {};
  const auto* begin = static_cast<const uint8_t*>(pdf->data());
  return std::vector<uint8_t>(begin, begin + pdf->size());
}