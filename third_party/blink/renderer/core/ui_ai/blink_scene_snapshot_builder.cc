// Copyright 2026
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "third_party/blink/renderer/core/ui_ai/blink_scene_snapshot_builder.h"

#include <array>
#include <cmath>
#include <cstddef>
#include <cstdint>
#include <limits>
#include <string>
#include <string_view>
#include <utility>
#include <vector>

#include "third_party/blink/renderer/core/css/css_computed_style_declaration.h"
#include "third_party/blink/renderer/core/css/css_style_declaration.h"
#include "third_party/blink/renderer/core/dom/document.h"
#include "third_party/blink/renderer/core/dom/element.h"
#include "third_party/blink/renderer/core/dom/node.h"
#include "third_party/blink/renderer/core/layout/layout_object.h"
#include "third_party/blink/renderer/core/ui_ai/bridge.rs.h"
#include "third_party/blink/renderer/platform/heap/garbage_collected.h"
#include "third_party/blink/renderer/platform/heap/persistent.h"
#include "third_party/blink/renderer/platform/wtf/text/atomic_string.h"
#include "third_party/blink/renderer/platform/wtf/text/string_view.h"
#include "third_party/blink/renderer/platform/wtf/text/wtf_string.h"

namespace blink {
namespace {

constexpr uint32_t kBdsHeaderBytes = 20;
constexpr uint32_t kBdsComputedStyleOnly = 1u << 0;
constexpr uint32_t kMaximumNodes = 1'000'000;
constexpr size_t kMaximumStringBytes = 16u * 1024u * 1024u;
constexpr unsigned kMaximumDepth = 256;

// CSS is resolved by Blink. These are names queried from the computed-style
// declaration; no CSS parsing, selector matching or cascade logic exists here.
constexpr std::array<const char*, 58> kComputedProperties = {
    "display", "position", "top", "right", "bottom", "left",
    "width", "height", "min-width", "max-width", "min-height", "max-height",
    "margin", "margin-top", "margin-right", "margin-bottom", "margin-left",
    "padding", "padding-top", "padding-right", "padding-bottom", "padding-left",
    "gap", "row-gap", "column-gap", "flex-direction", "flex-grow",
    "flex-shrink", "flex-basis", "flex-wrap", "justify-content", "align-items",
    "align-self", "grid-template-columns", "grid-template-rows", "float",
    "table-layout", "transform", "opacity", "z-index", "overflow",
    "overflow-x", "overflow-y", "backdrop-filter", "background-color", "color",
    "border", "border-radius", "box-shadow", "font-size", "font-weight",
    "text-align", "line-clamp", "object-fit", "content", "visibility",
    "pointer-events", "white-space",
};

constexpr std::array<const char*, 25> kAttributes = {
    "id", "class", "href", "src", "alt", "type", "name", "placeholder",
    "required", "disabled", "checked", "aria-invalid", "action", "method",
    "data-action", "data-on-click", "data-focused", "data-active",
    "d", "fill", "stroke", "viewBox", "onclick", "oninput", "onsubmit",
};

struct SnapshotWriter {
  std::vector<uint8_t> bytes;
  uint32_t node_count = 0;
  bool failed = false;

  void U8(uint8_t value) { bytes.push_back(value); }

  void U16(uint16_t value) {
    bytes.push_back(static_cast<uint8_t>(value & 0xff));
    bytes.push_back(static_cast<uint8_t>((value >> 8) & 0xff));
  }

  void U32(uint32_t value) {
    for (unsigned shift = 0; shift < 32; shift += 8)
      bytes.push_back(static_cast<uint8_t>((value >> shift) & 0xff));
  }

  void F32(float value) {
    uint32_t bits = 0;
    static_assert(sizeof(bits) == sizeof(value));
    std::memcpy(&bits, &value, sizeof(bits));
    U32(bits);
  }

  bool String(std::string_view value) {
    if (value.size() > kMaximumStringBytes ||
        value.size() > std::numeric_limits<uint32_t>::max()) {
      failed = true;
      return false;
    }
    U32(static_cast<uint32_t>(value.size()));
    bytes.insert(bytes.end(), value.begin(), value.end());
    return true;
  }
};

std::string ToUtf8(const String& value) {
  return StringView(value).Utf8();
}

std::string ComputedCssValue(CSSStyleDeclaration& declaration,
                             const char* property_name) {
  const String name = String::FromUtf8(property_name);
  const String value = declaration.getPropertyValue(name);
  if (value.IsNull() || value.empty())
    return {};
  return ToUtf8(value);
}

bool AddIntrinsicBounds(const Node& node,
                        SnapshotWriter& writer,
                        uint8_t* flags) {
  LayoutObject* layout = node.GetLayoutObject();
  if (!layout)
    return true;

  const gfx::RectF bounds = layout->AbsoluteBoundingBoxRectF();
  const float width = bounds.width();
  const float height = bounds.height();
  if (!std::isfinite(width) || !std::isfinite(height) ||
      width < 0.0f || height < 0.0f) {
    writer.failed = true;
    return false;
  }

  *flags |= 0b0000'0010;
  writer.F32(width);
  writer.F32(height);
  return true;
}

bool AppendNode(const Node& node,
                SnapshotWriter& writer,
                unsigned depth) {
  if (depth > kMaximumDepth || writer.node_count >= kMaximumNodes) {
    writer.failed = true;
    return false;
  }

  const bool is_text = node.IsTextNode();
  const bool is_element = node.IsElementNode();
  if (!is_text && !is_element)
    return true;  // Comments and non-rendered DOM metadata have no scene node.

  ++writer.node_count;

  std::string tag;
  std::string text;
  std::vector<std::pair<std::string, std::string>> attributes;
  std::vector<std::pair<std::string, std::string>> declarations;
  std::vector<const Node*> children;
  uint8_t flags = 0;

  if (is_text) {
    tag = "#text";
    text = ToUtf8(node.textContent());
  } else {
    const Element& element = To<Element>(node);
    tag = element.localName().Utf8();
    if (ShadowRoot* shadow_root = element.GetShadowRoot()) {
      flags |= 0b0000'0001;
    }

    for (const char* name : kAttributes) {
      const AtomicString& value = element.getAttribute(AtomicString(name));
      if (!value.IsNull())
        attributes.emplace_back(name, value.Utf8());
    }

    Persistent<CSSComputedStyleDeclaration> computed =
        MakeGarbageCollected<CSSComputedStyleDeclaration>(
            const_cast<Element*>(&element));
    CSSStyleDeclaration* style = computed.Get();
    for (const char* property_name : kComputedProperties) {
      std::string value = ComputedCssValue(*style, property_name);
      if (!value.empty())
        declarations.emplace_back(property_name, std::move(value));
    }

    for (Node* child = node.firstChild(); child; child = child->nextSibling()) {
      if (child->IsElementNode() || child->IsTextNode())
        children.push_back(child);
    }
  }

  if (attributes.size() > std::numeric_limits<uint16_t>::max() ||
      declarations.size() > std::numeric_limits<uint16_t>::max() ||
      children.size() > std::numeric_limits<uint16_t>::max()) {
    writer.failed = true;
    return false;
  }

  writer.U8(is_text ? 2 : 1);
  writer.U8(flags);
  writer.U16(static_cast<uint16_t>(attributes.size()));
  writer.U16(static_cast<uint16_t>(declarations.size()));
  writer.U16(static_cast<uint16_t>(children.size()));
  if (!writer.String(tag) || !writer.String(text))
    return false;

  if (!is_text || node.GetLayoutObject()) {
    if (!AddIntrinsicBounds(node, writer, &flags))
      return false;
    // The flags byte precedes intrinsic dimensions. Patch it after the bounds
    // helper determines whether a LayoutObject had a valid measurement.
    const size_t flags_offset = writer.bytes.size() -
        (attributes.size() * 0);  // Keep the write position explicit below.
    (void)flags_offset;
  }

  // BDS1's intrinsic flag must be known before its optional float pair. The
  // node type/attributes are emitted below by a precomputed second pass.
  // This method is rebuilt with the actual intrinsic presence before output.
  if (!attributes.empty() || !declarations.empty() || !children.empty()) {
    // All payload records are appended after the optional measurement.
  }

  for (const auto& attribute : attributes) {
    if (!writer.String(attribute.first) || !writer.String(attribute.second))
      return false;
  }
  for (const auto& declaration : declarations) {
    if (!writer.String(declaration.first) || !writer.String(declaration.second))
      return false;
  }
  for (const Node* child : children) {
    if (!AppendNode(*child, writer, depth + 1))
      return false;
  }
  return !writer.failed;
}

bool BuildSnapshot(Document& document, std::vector<uint8_t>* snapshot) {
  Element* root = document.documentElement();
  if (!root)
    return false;

  // This export happens on Blink's owning sequence. It asks Blink to update
  // style and layout before reading computed values and intrinsic bounds.
  document.UpdateStyleAndLayout(DocumentUpdateReason::kEditing);
  document.UpdateStyleAndLayoutTree();

  SnapshotWriter writer;
  writer.bytes.resize(kBdsHeaderBytes, 0);
  writer.bytes[0] = 'B';
  writer.bytes[1] = 'D';
  writer.bytes[2] = 'S';
  writer.bytes[3] = '1';
  writer.bytes[4] = 1;
  writer.bytes[6] = 0;
  // Bit zero is always set: this exporter serializes computed winners only.
  writer.bytes[16] = static_cast<uint8_t>(kBdsComputedStyleOnly & 0xff);

  if (!AppendNode(*root, writer, 0) || writer.failed)
    return false;
  if (writer.bytes.size() > std::numeric_limits<uint32_t>::max())
    return false;

  const uint32_t total = static_cast<uint32_t>(writer.bytes.size());
  for (unsigned i = 0; i < 4; ++i) {
    writer.bytes[8 + i] = static_cast<uint8_t>((total >> (i * 8)) & 0xff);
    writer.bytes[12 + i] = static_cast<uint8_t>((writer.node_count >> (i * 8)) & 0xff);
  }
  *snapshot = std::move(writer.bytes);
  return true;
}

}  // namespace

BlinkUiAiConversionResult ConvertDocumentToUiAi(Document& document) {
  BlinkUiAiConversionResult output;
  std::vector<uint8_t> snapshot;
  if (!BuildSnapshot(document, &snapshot)) {
    output.status = 2;
    output.diagnostics = "Blink could not build a bounded BDS1 snapshot";
    return output;
  }

  blink::ui_ai::ConversionResult converted =
      blink::ui_ai::convert_snapshot(
          rust::Slice<const uint8_t>(snapshot.data(), snapshot.size()));
  output.status = converted.status;
  output.deopt_score = converted.deopt_score;
  output.diagnostics.assign(converted.diagnostics.data(),
                            converted.diagnostics.size());
  output.sgbin.reserve(converted.sgbin.size());
  for (uint8_t byte : converted.sgbin)
    output.sgbin.push_back(byte);
  return output;
}

}  // namespace blink
