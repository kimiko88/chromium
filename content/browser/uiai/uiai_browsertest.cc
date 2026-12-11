// Copyright 2026
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include <string>
#include <vector>

#include "base/base_paths.h"
#include "base/files/file_util.h"
#include "base/files/scoped_temp_dir.h"
#include "base/path_service.h"
#include "base/time/elapsed_timer.h"
#include "content/public/test/browser_test.h"
#include "content/public/test/browser_test_utils.h"
#include "content/public/test/content_browser_test.h"
#include "third_party/uiai_engine/uiai_document_host.h"
#include "url/gurl.h"

namespace uiai {
namespace {

class UiAiEngineBrowserTest : public content::ContentBrowserTest {
 protected:
  void SetUpOnMainThread() override {
    ContentBrowserTest::SetUpOnMainThread();
    ASSERT_TRUE(temporary_directory_.CreateUniqueTempDir());
    policy_path_ = temporary_directory_.GetPath().AppendASCII("site-policy.cache");
    snapshot_path_ = temporary_directory_.GetPath().AppendASCII("snapshots");
  }

  UiAiDocumentHost MakeHost() {
    return UiAiDocumentHost(policy_path_, snapshot_path_);
  }

  std::string ReadLegacyShim() {
    base::FilePath source_root;
    EXPECT_TRUE(base::PathService::Get(base::DIR_SRC_ROOT, &source_root));
    std::string contents;
    EXPECT_TRUE(base::ReadFileToString(
        source_root.AppendASCII("components/ui_ai_lang/js/legacy_dom_shim.js"),
        &contents));
    return contents;
  }

  base::ScopedTempDir temporary_directory_;
  base::FilePath policy_path_;
  base::FilePath snapshot_path_;
};

IN_PROC_BROWSER_TEST_F(UiAiEngineBrowserTest,
                       AT01AT02TextUiAiAnimationDoesNotInvokeLayoutPerFrame) {
  ASSERT_TRUE(NavigateToURL(
      shell(), GURL("data:text/html,<html><body>UI-AI fast path</body></html>")));

  UiAiDocumentHost host = MakeHost();
  EXPECT_EQ(host.DecideNavigation(
                "animation-document", "text/uiai", "https://uiai.test", "/",
                /*enable_uiai_engine=*/false, /*force_deopt_count=*/-1,
                /*now_ms=*/1),
            DocumentMode::kSgbinFastPath);

  constexpr char kSource[] = R"(
      state opacity: f32 = 1.0
      anim offset: f32 = spring(160, 20, 1)
      layer(id: "root", w: 100px, h: 60px,
            opacity: $opacity, translate_x: $offset) {}
  )";
  std::vector<uint8_t> sgbin;
  ASSERT_TRUE(host.CompileNativeSource(kSource, &sgbin));
  std::vector<uint8_t> ops;
  std::vector<uint8_t> data;
  ASSERT_TRUE(host.PrepareFrame(
      "animation-document", sgbin, 100.0f, 60.0f, &ops, &data));
  ASSERT_EQ(host.layout_invocations_for_testing(), 1u);

  std::vector<scoped_refptr<cc::Layer>> node_layers(1);
  node_layers[0] = cc::Layer::Create();
  for (int frame = 0; frame < 20; ++frame) {
    std::vector<SignalOverride> signals;
    signals.push_back(SignalOverride{0, 0.25f + frame * 0.02f});
    signals.push_back(SignalOverride{1, static_cast<float>(frame * 2)});
    ASSERT_TRUE(host.UpdateCompositorOnly(
        "animation-document", signals, node_layers));
    EXPECT_EQ(host.layout_invocations_for_testing(), 1u);
  }

  EXPECT_FLOAT_EQ(node_layers[0]->opacity(), 0.63f);
  EXPECT_FALSE(node_layers[0]->transform().IsIdentity());
  EXPECT_EQ(host.ClassifyFrameWork(/*dirty_flag=*/1),
            FrameWork::kCompositorOnly);
}

IN_PROC_BROWSER_TEST_F(UiAiEngineBrowserTest,
                       AT13AttachShadowRequestsBlinkDeoptAndPersistsPolicy) {
  ASSERT_TRUE(NavigateToURL(
      shell(), GURL("data:text/html,<html><body><input id='email' "
                    "name='email' value='seed'></body></html>")));

  std::string shim = ReadLegacyShim();
  ASSERT_FALSE(shim.empty());
  const std::string install_script = R"(
    window.__uiaiSharedFlags = new ArrayBuffer(12);
    window.__uiaiHost = {
      isLegacyPage: true,
      signalGet: () => null,
      queueSignal: () => {},
      getBox: () => null,
      resolveId: () => null,
      queryLegacyAttribute: () => [],
      getNodeInfo: () => ({}),
      getText: () => "",
      getValue: () => "",
      queueText: () => {},
      queueValue: () => {},
      queueProperty: () => {},
      queueToggleClass: () => {},
      hasClass: () => false,
      scheduleCommit: () => {},
      setEventBatchCallback: () => {},
    };
  )";
  ASSERT_TRUE(content::ExecJs(shell(), install_script));
  ASSERT_TRUE(content::ExecJs(shell(), shim));
  ASSERT_TRUE(content::ExecJs(shell(), R"(
    document.getElementById("email").value = "preserved@example.test";
    window.scrollTo(0, 125);
    document.body.attachShadow({mode: "open"});
    window.__uiaiPreservedState =
        window.__uiaiCapturePreservedState("Element.attachShadow");
  )"));

  EXPECT_EQ(content::EvalJs(
                shell(), "new Uint32Array(window.__uiaiSharedFlags)[2]"),
            1);

  const std::string preserved_state =
      content::EvalJs(shell(), "window.__uiaiPreservedState").ExtractString();
  EXPECT_NE(preserved_state.find("preserved@example.test"), std::string::npos);
  EXPECT_NE(preserved_state.find("Element.attachShadow"), std::string::npos);

  UiAiDocumentHost host = MakeHost();
  EXPECT_EQ(host.DecideNavigation(
                "legacy-spa", "text/html", "https://uiai.test", "/account",
                /*enable_uiai_engine=*/true, /*force_deopt_count=*/0,
                /*now_ms=*/100),
            DocumentMode::kSgbinFastPath);
  const uint32_t flags[] = {0, 1, 1};
  EXPECT_TRUE(host.ObserveSharedFlags(
      "legacy-spa", flags, 101, preserved_state));
  EXPECT_EQ(host.mode(), DocumentMode::kBlinkFallback);
  ASSERT_TRUE(host.SaveSitePolicyCache());

  UiAiDocumentHost next_navigation = MakeHost();
  ASSERT_TRUE(next_navigation.LoadSitePolicyCache(102));
  EXPECT_EQ(next_navigation.DecideNavigation(
                "legacy-spa-next", "text/html", "https://uiai.test",
                "/account/profile", /*enable_uiai_engine=*/true,
                /*force_deopt_count=*/0, /*now_ms=*/103),
            DocumentMode::kBlinkFallback);
}

IN_PROC_BROWSER_TEST_F(UiAiEngineBrowserTest,
                       AT14HydratedSnapshotIsReusableThroughMmap) {
  ASSERT_TRUE(NavigateToURL(
      shell(), GURL("data:text/html,<html><body>SPA shell</body></html>")));

  UiAiDocumentHost first_visit = MakeHost();
  EXPECT_EQ(first_visit.DecideNavigation(
                "spa-first", "text/uiai", "https://uiai.test", "/dashboard",
                /*enable_uiai_engine=*/false, /*force_deopt_count=*/-1,
                /*now_ms=*/1000),
            DocumentMode::kSgbinFastPath);
  EXPECT_FALSE(first_visit.IsHydrationReady("spa-first", 17, 1000));
  EXPECT_TRUE(first_visit.IsHydrationReady("spa-first", 17, 1150));
  EXPECT_TRUE(first_visit.IsHydrated("spa-first", 1150));

  constexpr char kAppShell[] = R"(
      col(id: "app-shell", w: 320px, h: 200px) {
        box(id: "navigation", w: 320px, h: 48px) {}
        text(id: "title", intrinsic_w: 80px, intrinsic_h: 24px) "Dashboard"
      }
  )";
  std::vector<uint8_t> sgbin;
  ASSERT_TRUE(first_visit.CompileNativeSource(kAppShell, &sgbin));
  ASSERT_TRUE(first_visit.StorePostHydrationSnapshot(
      "partition-a", "/dashboard", sgbin, 1150, 17));

  // A fresh host models the next navigation in the same StoragePartition.
  UiAiDocumentHost second_visit = MakeHost();
  base::ElapsedTimer mmap_timer;
  ASSERT_TRUE(second_visit.MapPostHydrationSnapshot(
      "partition-a", "/dashboard"));
  EXPECT_LT(mmap_timer.Elapsed(), base::Milliseconds(1));
  EXPECT_TRUE(second_visit.ValidateSgbin(second_visit.mapped_snapshot()));
  EXPECT_EQ(second_visit.mapped_snapshot()[0], 'S');
  EXPECT_EQ(second_visit.mapped_snapshot()[1], 'G');
  EXPECT_EQ(second_visit.mapped_snapshot()[2], 'B');
  EXPECT_EQ(second_visit.mapped_snapshot()[3], '1');
}

}  // namespace
}  // namespace uiai
