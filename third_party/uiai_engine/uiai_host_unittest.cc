// Copyright 2026
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "third_party/uiai_engine/uiai_paint_controller.h"
#include "third_party/uiai_engine/uiai_compositor_layer.h"
#include "third_party/uiai_engine/uiai_document_host.h"

#include <array>
#include <bit>
#include <cstdint>
#include <string>
#include <vector>

#include "third_party/skia/include/core/SkColor.h"
#include "third_party/skia/include/core/SkPixmap.h"
#include "third_party/skia/include/core/SkSurface.h"
#include "base/files/file_util.h"
#include "base/files/scoped_temp_dir.h"
#include "testing/gtest/include/gtest/gtest.h"

namespace uiai {
namespace {

void AppendU16(std::vector<uint8_t>* bytes, uint16_t value) {
  bytes->push_back(value & 0xff);
  bytes->push_back((value >> 8) & 0xff);
}
void AppendU32(std::vector<uint8_t>* bytes, uint32_t value) {
  bytes->push_back(value & 0xff);
  bytes->push_back((value >> 8) & 0xff);
  bytes->push_back((value >> 16) & 0xff);
  bytes->push_back((value >> 24) & 0xff);
}
void AppendF32(std::vector<uint8_t>* bytes, float value) {
  AppendU32(bytes, std::bit_cast<uint32_t>(value));
}

void AppendOp(std::vector<uint8_t>* bytes,
              uint16_t opcode,
              const std::array<float, 4>& bounds,
              const std::array<float, 16>& values,
              uint32_t color,
              uint32_t resource_id = 0,
              uint32_t data_offset = 0,
              uint32_t data_len = 0) {
  AppendU16(bytes, opcode);
  AppendU16(bytes, 0);
  AppendU32(bytes, resource_id);
  for (float value : bounds)
    AppendF32(bytes, value);
  for (float value : values)
    AppendF32(bytes, value);
  AppendU32(bytes, color);
  AppendU32(bytes, data_offset);
  AppendU32(bytes, data_len);
  ASSERT_EQ(bytes->size() % UiaiPaintController::kPaintOpRecordSize, 0u);
}

std::array<float, 16> EmptyValues() {
  return {};
}

TEST(UiAiCompositorLayerTest, RecordsRasterizedFrameIntoCcDisplayList) {
  UiAiCompositorLayer layer;
  std::vector<uint8_t> operations;
  AppendOp(&operations, 1, {2, 2, 10, 10}, EmptyValues(), 0xff0000ff);

  ASSERT_TRUE(layer.UpdateFrame(operations, {}, 16.0f, 16.0f, 1.0f, 1));
  ASSERT_TRUE(layer.has_frame());
  ASSERT_TRUE(layer.layer());
  EXPECT_EQ(layer.layer()->blend_mode(), SkBlendMode::kSrc);
  EXPECT_EQ(layer.layer()->bounds(), gfx::Size(16, 16));

  auto display_list = layer.PaintContentsToDisplayList();
  ASSERT_TRUE(display_list);
  EXPECT_GT(display_list->TotalOpCount(), 0u);

  auto surface = SkSurface::MakeRasterN32Premul(16, 16);
  ASSERT_TRUE(surface);
  surface->getCanvas()->clear(SK_ColorTRANSPARENT);
  display_list->Raster(surface->getCanvas());
  surface->flushAndSubmit();

  SkPixmap pixels;
  ASSERT_TRUE(surface->peekPixels(&pixels));
  EXPECT_EQ(pixels.getColor(4, 4), SK_ColorRED);
  EXPECT_EQ(pixels.getColor(0, 0), SK_ColorTRANSPARENT);
}

TEST(UiAiCompositorLayerTest, ReusesImageForAnUnchangedPaintGeneration) {
  UiAiCompositorLayer layer;
  std::vector<uint8_t> red_operations;
  std::vector<uint8_t> blue_operations;
  AppendOp(&red_operations, 1, {0, 0, 16, 16}, EmptyValues(), 0xff0000ff);
  AppendOp(&blue_operations, 1, {0, 0, 16, 16}, EmptyValues(), 0x0000ffff);

  ASSERT_TRUE(layer.UpdateFrame(red_operations, {}, 16.0f, 16.0f, 1.0f, 7));
  EXPECT_EQ(layer.paint_generation(), 7u);
  // A changed buffer without a new generation violates the runtime contract;
  // the existing immutable image must be reused without replaying the buffer.
  EXPECT_TRUE(layer.UpdateFrame(blue_operations, {}, 16.0f, 16.0f, 1.0f, 7));

  auto display_list = layer.PaintContentsToDisplayList();
  auto surface = SkSurface::MakeRasterN32Premul(16, 16);
  ASSERT_TRUE(surface);
  surface->getCanvas()->clear(SK_ColorTRANSPARENT);
  display_list->Raster(surface->getCanvas());
  surface->flushAndSubmit();

  SkPixmap pixels;
  ASSERT_TRUE(surface->peekPixels(&pixels));
  EXPECT_EQ(pixels.getColor(8, 8), SK_ColorRED);
}

TEST(UiAiCompositorLayerTest, FailedFrameKeepsLastCommittedImage) {
  UiAiCompositorLayer layer;
  std::vector<uint8_t> operations;
  AppendOp(&operations, 1, {0, 0, 16, 16}, EmptyValues(), 0x00ff00ff);
  ASSERT_TRUE(layer.UpdateFrame(operations, {}, 16.0f, 16.0f, 1.0f, 1));

  const std::array<uint8_t, 3> malformed = {1, 2, 3};
  EXPECT_FALSE(layer.UpdateFrame(malformed, {}, 16.0f, 16.0f, 1.0f, 2));
  EXPECT_TRUE(layer.has_frame());

  auto display_list = layer.PaintContentsToDisplayList();
  auto surface = SkSurface::MakeRasterN32Premul(16, 16);
  ASSERT_TRUE(surface);
  surface->getCanvas()->clear(SK_ColorTRANSPARENT);
  display_list->Raster(surface->getCanvas());
  surface->flushAndSubmit();

  SkPixmap pixels;
  ASSERT_TRUE(surface->peekPixels(&pixels));
  EXPECT_EQ(pixels.getColor(8, 8), SK_ColorGREEN);
}

TEST(UiaiPaintControllerTest, RasterizesRectGradientAndClipWithExactPixels) {
  UiaiPaintController controller;
  std::vector<uint8_t> operations;
  const std::array<float, 4> red_card = {0, 0, 16, 16};
  AppendOp(&operations, 1, red_card, EmptyValues(), 0xff0000ff);

  const std::array<float, 4> gradient_bounds = {20, 20, 20, 20};
  auto gradient_values = EmptyValues();
  gradient_values[0] = 20.5f;
  gradient_values[1] = 30.5f;
  gradient_values[2] = 39.5f;
  gradient_values[3] = 30.5f;
  AppendOp(&operations, 3, gradient_bounds, gradient_values,
           0xff0000ff, 0x0000ffff);

  const std::array<float, 4> clip_bounds = {45, 0, 10, 20};
  AppendOp(&operations, 12, clip_bounds, EmptyValues(), 0);
  const std::array<float, 4> green_rect = {40, 0, 20, 20};
  AppendOp(&operations, 1, green_rect, EmptyValues(), 0x00ff00ff);
  AppendOp(&operations, 13, {}, EmptyValues(), 0);

  auto surface = SkSurface::MakeRasterN32Premul(64, 48);
  ASSERT_TRUE(surface);
  SkCanvas* canvas = surface->getCanvas();
  canvas->clear(SK_ColorTRANSPARENT);
  ASSERT_TRUE(controller.Replay(operations, {}, canvas));
  surface->flushAndSubmit();

  SkPixmap pixels;
  ASSERT_TRUE(surface->peekPixels(&pixels));
  EXPECT_EQ(pixels.getColor(4, 4), SK_ColorRED);
  EXPECT_EQ(pixels.getColor(20, 30), SK_ColorRED);
  EXPECT_EQ(pixels.getColor(39, 30), SK_ColorBLUE);
  EXPECT_EQ(pixels.getColor(47, 5), SK_ColorGREEN);
  EXPECT_EQ(pixels.getColor(57, 5), SK_ColorTRANSPARENT);
}

TEST(UiaiPaintControllerTest, ProducesNonEmptyNativePdf) {
  UiaiPaintController controller;
  std::vector<uint8_t> operations;
  const std::array<float, 4> bounds = {10, 10, 90, 50};
  AppendOp(&operations, 1, bounds, EmptyValues(), 0x336699ff);

  const std::vector<uint8_t> pdf =
      controller.RenderToSkPdf(operations, {}, 120, 80);
  ASSERT_GT(pdf.size(), 0u);
  ASSERT_GE(pdf.size(), 4u);
  EXPECT_EQ(std::string(pdf.begin(), pdf.begin() + 4), "%PDF");
}

TEST(UiaiPaintControllerTest, ReplaysOnePaintStreamAcrossMultiplePdfPages) {
  UiaiPaintController controller;
  std::vector<uint8_t> operations;
  const std::array<float, 4> card = {4, 4, 32, 24};
  AppendOp(&operations, 1, card, EmptyValues(), 0x336699ff);

  const std::vector<uint8_t> one_page =
      controller.RenderToSkPdf(operations, {}, 120.0f, 80.0f,
                               /*content_height_css_px=*/60.0f);
  const std::vector<uint8_t> three_pages =
      controller.RenderToSkPdf(operations, {}, 120.0f, 80.0f,
                               /*content_height_css_px=*/240.0f);
  ASSERT_FALSE(one_page.empty());
  ASSERT_FALSE(three_pages.empty());
  EXPECT_GT(three_pages.size(), one_page.size());
  EXPECT_EQ(std::string(three_pages.begin(), three_pages.begin() + 4), "%PDF");
}

TEST(UiaiDocumentHostTest, PdfUsesTheFullHybridDocumentHeight) {
  base::ScopedTempDir temporary_directory;
  ASSERT_TRUE(temporary_directory.CreateUniqueTempDir());
  uiai::UiAiDocumentHost host(
      temporary_directory.GetPath().AppendASCII("policy.cache"),
      temporary_directory.GetPath().AppendASCII("snapshots"));

  std::vector<uint8_t> sgbin;
  constexpr char kLongDocument[] = R"(
    col(id: "root", w: 160px, h: 300px, pad: 8px) {
      box(id: "page-content", w: 144px, h: 280px, bg: #336699) {}
    }
  )";
  ASSERT_TRUE(host.CompileNativeSource(kLongDocument, &sgbin));
  const std::vector<uint8_t> pdf =
      host.RenderToSkPdf(sgbin, /*page_width_pt=*/120.0f,
                         /*page_height_pt=*/80.0f);
  ASSERT_GT(pdf.size(), 4u);
  EXPECT_EQ(std::string(pdf.begin(), pdf.begin() + 4), "%PDF");
  EXPECT_EQ(host.layout_invocations_for_testing(), 1u);
}

TEST(UiaiDocumentHostTest, AT01AT02CompositorOnlyFrameSkipsLayout) {
  base::ScopedTempDir temporary_directory;
  ASSERT_TRUE(temporary_directory.CreateUniqueTempDir());
  uiai::UiAiDocumentHost host(
      temporary_directory.GetPath().AppendASCII("policy.cache"),
      temporary_directory.GetPath().AppendASCII("snapshots"));

  EXPECT_EQ(host.DecideNavigation(
                "doc-native", "text/uiai", "https://example.test", "/app",
                /*enable_uiai_engine=*/false, /*force_deopt_count=*/-1,
                /*now_ms=*/1),
            uiai::DocumentMode::kSgbinFastPath);

  EXPECT_EQ(host.ClassifyFrameWork(/*dirty_flag=*/1),
            uiai::FrameWork::kCompositorOnly);
  EXPECT_EQ(host.layout_invocations_for_testing(), 0u);
}

TEST(UiaiDocumentHostTest, AT01AT02AnimatedSignalsReuseTheCachedLayout) {
  base::ScopedTempDir temporary_directory;
  ASSERT_TRUE(temporary_directory.CreateUniqueTempDir());
  uiai::UiAiDocumentHost host(
      temporary_directory.GetPath().AppendASCII("policy.cache"),
      temporary_directory.GetPath().AppendASCII("snapshots"));

  EXPECT_EQ(host.DecideNavigation(
                "animated-native", "text/uiai", "https://example.test", "/",
                /*enable_uiai_engine=*/false, /*force_deopt_count=*/-1,
                /*now_ms=*/1),
            uiai::DocumentMode::kSgbinFastPath);

  constexpr char kSource[] = R"(
      state opacity: f32 = 1.0
      anim offset: f32 = spring(160, 20, 1)
      layer(id: "root", w: 100px, h: 60px,
            opacity: $opacity, translate_x: $offset) {}
  )";
  std::vector<uint8_t> sgbin;
  ASSERT_TRUE(host.CompileNativeSource(kSource, &sgbin));
  ASSERT_TRUE(host.ValidateSgbin(sgbin));

  std::vector<uint8_t> paint_ops;
  std::vector<uint8_t> paint_data;
  ASSERT_TRUE(host.PrepareFrame(
      "animated-native", sgbin, 100.0f, 60.0f,
      &paint_ops, &paint_data));
  ASSERT_EQ(host.layout_invocations_for_testing(), 1u);

  std::vector<scoped_refptr<cc::Layer>> node_layers(1);
  node_layers[0] = cc::Layer::Create();
  std::vector<uiai::SignalOverride> signals;
  signals.push_back(uiai::SignalOverride{0, 0.35f});
  signals.push_back(uiai::SignalOverride{1, 24.0f});

  ASSERT_TRUE(host.UpdateCompositorOnly(
      "animated-native", signals, node_layers));
  EXPECT_FLOAT_EQ(node_layers[0]->opacity(), 0.35f);
  EXPECT_FALSE(node_layers[0]->transform().IsIdentity());
  // Animation frames update the compositor properties only. The cached
  // LayoutResult remains the one produced for the initial frame.
  EXPECT_EQ(host.layout_invocations_for_testing(), 1u);
}

TEST(UiaiDocumentHostTest, AT13RuntimeTrapPersistsPreferBlinkForSevenDays) {
  base::ScopedTempDir temporary_directory;
  ASSERT_TRUE(temporary_directory.CreateUniqueTempDir());
  const base::FilePath cache_path =
      temporary_directory.GetPath().AppendASCII("policy.cache");
  const base::FilePath snapshots =
      temporary_directory.GetPath().AppendASCII("snapshots");

  {
    uiai::UiAiDocumentHost host(cache_path, snapshots);
    EXPECT_EQ(host.DecideNavigation(
                  "doc-spa", "text/html", "https://example.test", "/account",
                  /*enable_uiai_engine=*/true, /*force_deopt_count=*/0,
                  /*now_ms=*/100),
              uiai::DocumentMode::kSgbinFastPath);
    const uint32_t shared_flags[] = {0, 0, 1};
    EXPECT_TRUE(host.ObserveSharedFlags(
        "doc-spa", shared_flags, 101,
        R"({"formValues":{"email":"a@example.test"},"scrollY":500})"));
    EXPECT_EQ(host.mode(), uiai::DocumentMode::kBlinkFallback);
    // ObserveSharedFlags persists PreferBlink before Blink resumes.
    EXPECT_TRUE(base::PathExists(cache_path));
  }

  {
    uiai::UiAiDocumentHost next_navigation(cache_path, snapshots);
    ASSERT_TRUE(next_navigation.LoadSitePolicyCache(102));
    EXPECT_EQ(next_navigation.DecideNavigation(
                  "doc-next", "text/html", "https://example.test",
                  "/account/profile", /*enable_uiai_engine=*/true,
                  /*force_deopt_count=*/0, /*now_ms=*/103),
              uiai::DocumentMode::kBlinkFallback);
    EXPECT_EQ(next_navigation.DecideNavigation(
                  "doc-other", "text/html", "https://other.test",
                  "/account/profile", /*enable_uiai_engine=*/true,
                  /*force_deopt_count=*/0, /*now_ms=*/103),
              uiai::DocumentMode::kSgbinFastPath);
  }
}

TEST(UiaiDocumentHostTest, AT14MapsHydratedSnapshotForTheNextAppShellFrame) {
  base::ScopedTempDir temporary_directory;
  ASSERT_TRUE(temporary_directory.CreateUniqueTempDir());
  const base::FilePath cache_path =
      temporary_directory.GetPath().AppendASCII("policy.cache");
  const base::FilePath snapshots =
      temporary_directory.GetPath().AppendASCII("snapshots");

  std::vector<uint8_t> app_shell;
  {
    uiai::UiAiDocumentHost first_visit(cache_path, snapshots);
    constexpr char kSource[] = R"(
      col(id: "root", w: 320px, h: 240px, pad: 12px) {
        box(id: "app-shell", w: 296px, h: 180px, bg: #336699) {}
      }
    )";
    ASSERT_TRUE(first_visit.CompileNativeSource(kSource, &app_shell));
    ASSERT_TRUE(first_visit.ValidateSgbin(app_shell));
    // The first observation starts the stability window; the snapshot is not
    // written until the same scene has remained stable for 150 ms.
    EXPECT_FALSE(first_visit.SnapshotHydratedSceneIfReady(
        "app-shell-first-visit", "profile-partition", "/app/", app_shell,
        /*now_ms=*/1500, /*scene_fingerprint=*/0x1234));
    ASSERT_TRUE(first_visit.SnapshotHydratedSceneIfReady(
        "app-shell-first-visit", "profile-partition", "/app/", app_shell,
        /*now_ms=*/1650, /*scene_fingerprint=*/0x1234));
  }

  uiai::UiAiDocumentHost next_visit(cache_path, snapshots);
  bool mapped = false;
  EXPECT_EQ(next_visit.DecideNavigationWithSnapshot(
                "app-shell-next-visit", "text/html",
                "https://example.test", "/app?tab=overview",
                "profile-partition", /*enable_uiai_engine=*/true,
                /*force_deopt_count=*/0, /*now_ms=*/1700, &mapped),
            uiai::DocumentMode::kSgbinFastPath);
  ASSERT_TRUE(mapped);

  const base::span<const uint8_t> mapped_bytes =
      next_visit.mapped_snapshot();
  ASSERT_FALSE(mapped_bytes.empty());
  EXPECT_TRUE(next_visit.ValidateSgbin(mapped_bytes));

  std::vector<uint8_t> operations;
  std::vector<uint8_t> data;
  ASSERT_TRUE(next_visit.PrepareFrameFromMappedSnapshot(
      "app-shell-next-visit", 320.0f, 240.0f, &operations, &data));
  EXPECT_FALSE(operations.empty());
  EXPECT_EQ(next_visit.layout_invocations_for_testing(), 1u);
}

TEST(UiaiPaintControllerTest, RejectsUnbalancedAndMismatchedPushPopRecords) {
  UiaiPaintController controller;
  std::vector<uint8_t> operations;
  AppendOp(&operations, 12, {0, 0, 10, 10}, EmptyValues(), 0);
  auto surface = SkSurface::MakeRasterN32Premul(16, 16);
  ASSERT_TRUE(surface);
  EXPECT_FALSE(controller.Replay(operations, {}, surface->getCanvas()));

  // A transform push must not be closed by PopClip, even though both map to
  // SkCanvas save/restore internally.
  operations.clear();
  AppendOp(&operations, 10, {}, EmptyValues(), 0);
  AppendOp(&operations, 13, {}, EmptyValues(), 0);
  EXPECT_FALSE(controller.Replay(operations, {}, surface->getCanvas()));

  operations.clear();
  AppendOp(&operations, 12, {0, 0, 10, 10}, EmptyValues(), 0);
  EXPECT_FALSE(controller.Replay(
      base::span<const uint8_t>(operations).first(operations.size() - 1),
      {}, surface->getCanvas()));
}

TEST(UiaiPaintControllerTest, StrictCompositorReplayRejectsUnresolvedImages) {
  UiaiPaintController controller;
  std::vector<uint8_t> operations;
  const std::vector<uint8_t> data = {'i', 'm', 'g'};
  AppendOp(&operations, 7, {0, 0, 16, 16}, EmptyValues(),
           0xffffffff, /*resource_id=*/0, /*data_offset=*/0,
           /*data_len=*/static_cast<uint32_t>(data.size()));
  auto surface = SkSurface::MakeRasterN32Premul(16, 16);
  ASSERT_TRUE(surface);
  EXPECT_FALSE(controller.Replay(
      operations, data, surface->getCanvas(),
      UiaiPaintController::ImageResolver(),
      /*require_complete_output=*/true));
}

TEST(UiaiPaintControllerTest, StrictCompositorReplayRejectsCssShadowPayload) {
  UiaiPaintController controller;
  std::vector<uint8_t> operations;
  const std::vector<uint8_t> data = {
      '4', 'p', 'x', ' ', '4', 'p', 'x', ' ', '8', 'p', 'x'};
  AppendOp(&operations, 4, {0, 0, 16, 16}, EmptyValues(),
           0x00000066, /*resource_id=*/0, /*data_offset=*/0,
           static_cast<uint32_t>(data.size()));
  auto surface = SkSurface::MakeRasterN32Premul(16, 16);
  ASSERT_TRUE(surface);
  EXPECT_FALSE(controller.Replay(
      operations, data, surface->getCanvas(),
      UiaiPaintController::ImageResolver(),
      /*require_complete_output=*/true));
}

TEST(UiaiPaintControllerTest, StrictCompositorReplayRejectsUnsupportedTextStyle) {
  UiaiPaintController controller;
  std::vector<uint8_t> operations;
  const std::vector<uint8_t> data = {'t', 'e', 'x', 't'};
  auto values = EmptyValues();
  values[0] = 16.0f;
  values[1] = 400.0f;
  AppendOp(&operations, 6, {0, 0, 16, 16}, values,
           0x000000ff, /*resource_id=*/0, /*data_offset=*/0,
           static_cast<uint32_t>(data.size()));
  // Text flags outside the explicit start/center/end/justify ABI are not
  // silently rendered as the default alignment by the strict compositor.
  operations[2] = 0xff;
  operations[3] = 0xff;
  auto surface = SkSurface::MakeRasterN32Premul(16, 16);
  ASSERT_TRUE(surface);
  EXPECT_FALSE(controller.Replay(
      operations, data, surface->getCanvas(),
      UiaiPaintController::ImageResolver(),
      /*require_complete_output=*/true));
}

TEST(UiaiPaintControllerTest, StrictCompositorReplayRejectsBackdropBlur) {
  UiaiPaintController controller;
  std::vector<uint8_t> operations;
  AppendOp(&operations, 14, {0, 0, 16, 16}, EmptyValues(), 0);
  auto surface = SkSurface::MakeRasterN32Premul(16, 16);
  ASSERT_TRUE(surface);
  EXPECT_FALSE(controller.Replay(
      operations, {}, surface->getCanvas(),
      UiaiPaintController::ImageResolver(),
      /*require_complete_output=*/true));
}

TEST(UiaiPaintControllerTest, RejectsPaintOpPayloadOutsideDataArena) {
  UiaiPaintController controller;
  std::vector<uint8_t> operations;
  AppendOp(&operations, 5, {0, 0, 16, 16}, EmptyValues(),
           0x000000ff, /*resource_id=*/0, /*data_offset=*/1,
           /*data_len=*/4);
  auto surface = SkSurface::MakeRasterN32Premul(16, 16);
  ASSERT_TRUE(surface);
  EXPECT_FALSE(controller.Replay(operations, {}, surface->getCanvas()));
}

}  // namespace
}  // namespace uiai
