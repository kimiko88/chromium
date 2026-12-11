// Copyright 2026
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#ifndef THIRD_PARTY_BLINK_RENDERER_CORE_UI_AI_BLINK_SCENE_SNAPSHOT_BUILDER_H_
#define THIRD_PARTY_BLINK_RENDERER_CORE_UI_AI_BLINK_SCENE_SNAPSHOT_BUILDER_H_

#include <cstdint>
#include <string>
#include <vector>

#include "third_party/blink/renderer/core/core_export.h"

namespace blink {

class Document;

// status: 0 = converted without ForceDeopt, 1 = converted with ForceDeopt,
// 2 = snapshot / conversion error. A non-zero status requires the caller to
// keep the legacy Blink rendering path active for the affected document.
struct BlinkUiAiConversionResult {
  uint32_t status = 2;
  uint32_t deopt_score = 0;
  std::vector<uint8_t> sgbin;
  std::string diagnostics;
};

// Exports Blink's parsed DOM and computed-style winners. This does not mutate
// the DOM, change the compositor tree, or replace Blink's rendering path.
CORE_EXPORT BlinkUiAiConversionResult ConvertDocumentToUiAi(Document&);

}  // namespace blink

#endif  // THIRD_PARTY_BLINK_RENDERER_CORE_UI_AI_BLINK_SCENE_SNAPSHOT_BUILDER_H_
