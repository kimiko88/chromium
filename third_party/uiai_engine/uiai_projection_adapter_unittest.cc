// Copyright 2026
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "third_party/uiai_engine/uiai_projection_adapter.h"

#include <string>
#include <vector>

#include "components/autofill/core/common/form_field_data.h"
#include "testing/gtest/include/gtest/gtest.h"
#include "ui/accessibility/ax_enums.mojom.h"

namespace uiai {
namespace {

TEST(UiaiProjectionAdapterTest, BuildsNativeAXTreeUpdate) {
  constexpr char kProjection[] = R"json(
    {
      "rootId": 2147483647,
      "nodes": [
        {
          "id": 2147483647,
          "parentId": null,
          "role": "rootWebArea",
          "name": "",
          "value": null,
          "childIds": [1],
          "bounds": {"x":0,"y":0,"width":800,"height":600},
          "hierarchicalLevel": null,
          "disabled": false,
          "focused": false,
          "checked": false,
          "invalid": false
        },
        {
          "id": 1,
          "parentId": 2147483647,
          "role": "image",
          "name": "Architecture diagram",
          "value": null,
          "childIds": [],
          "bounds": {"x":12,"y":24,"width":160,"height":100},
          "hierarchicalLevel": null,
          "disabled": false,
          "focused": false,
          "checked": false,
          "invalid": false
        }
      ]
    })json";

  ui::AXTreeUpdate update;
  ASSERT_TRUE(BuildAXTreeUpdateFromJson(kProjection, &update));
  ASSERT_EQ(update.root_id, 2147483647);
  ASSERT_EQ(update.nodes.size(), 2u);
  EXPECT_EQ(update.nodes[0].role, ax::mojom::Role::kRootWebArea);
  ASSERT_EQ(update.nodes[0].child_ids.size(), 1u);
  EXPECT_EQ(update.nodes[0].child_ids[0], 1);

  const ui::AXNodeData& image = update.nodes[1];
  EXPECT_EQ(image.role, ax::mojom::Role::kImage);
  EXPECT_EQ(image.GetStringAttribute(ax::mojom::StringAttribute::kName),
            "Architecture diagram");
  EXPECT_EQ(image.relative_bounds.offset_container_id, 2147483647);
  EXPECT_FLOAT_EQ(image.relative_bounds.bounds.x(), 12.0f);
  EXPECT_FLOAT_EQ(image.relative_bounds.bounds.y(), 24.0f);
  EXPECT_FLOAT_EQ(image.relative_bounds.bounds.width(), 160.0f);
  EXPECT_FLOAT_EQ(image.relative_bounds.bounds.height(), 100.0f);
}

TEST(UiaiProjectionAdapterTest, RejectsInvalidAXReferencesAndCycles) {
  constexpr char kBrokenTree[] = R"json(
    {
      "rootId": 2147483647,
      "nodes": [
        {
          "id": 2147483647, "parentId": null, "role": "rootWebArea",
          "name": "", "value": null, "childIds": [1],
          "bounds": {"x":0,"y":0,"width":100,"height":100},
          "hierarchicalLevel": null, "disabled": false, "focused": false,
          "checked": false, "invalid": false
        },
        {
          "id": 1, "parentId": 2147483647, "role": "genericContainer",
          "name": "", "value": null, "childIds": [2147483647],
          "bounds": {"x":0,"y":0,"width":10,"height":10},
          "hierarchicalLevel": null, "disabled": false, "focused": false,
          "checked": false, "invalid": false
        }
      ]
    })json";

  ui::AXTreeUpdate update;
  EXPECT_FALSE(BuildAXTreeUpdateFromJson(kBrokenTree, &update));
}

TEST(UiaiProjectionAdapterTest, BuildsAutofillFormDataAndResolvesAction) {
  constexpr char kForms[] = R"json(
    [
      {
        "nodeIdx": 3,
        "rendererId": 4,
        "id": "login",
        "name": "login",
        "action": "/session",
        "method": "post",
        "fields": [
          {
            "nodeIdx": 4,
            "rendererId": 5,
            "id": "username",
            "name": "username",
            "inputKind": "email",
            "placeholder": "Email address",
            "autocomplete": "username",
            "value": "",
            "required": true,
            "disabled": false,
            "bounds": {"x":20,"y":30,"width":320,"height":36}
          }
        ]
      }
    ])json";

  std::vector<autofill::FormData> forms;
  ASSERT_TRUE(BuildAutofillFormsFromJson(
      kForms, GURL("https://example.test/login"), &forms));
  ASSERT_EQ(forms.size(), 1u);
  EXPECT_EQ(forms[0].name(), u"login");
  EXPECT_EQ(forms[0].action(), GURL("https://example.test/session"));
  ASSERT_EQ(forms[0].fields().size(), 1u);

  const autofill::FormFieldData& field = forms[0].fields()[0];
  EXPECT_EQ(field.name(), u"username");
  EXPECT_EQ(field.id_attribute(), u"username");
  EXPECT_EQ(field.form_control_type(), autofill::FormControlType::kInputEmail);
  EXPECT_EQ(field.placeholder_attribute(), u"Email address");
  EXPECT_EQ(field.autocomplete_attribute(), "username");
  EXPECT_TRUE(field.is_enabled());
  EXPECT_TRUE(field.is_focusable());
  EXPECT_FLOAT_EQ(field.bounds().x(), 20.0f);
  EXPECT_FLOAT_EQ(field.bounds().y(), 30.0f);
  EXPECT_FLOAT_EQ(field.bounds().width(), 320.0f);
  EXPECT_FLOAT_EQ(field.bounds().height(), 36.0f);
}

TEST(UiaiProjectionAdapterTest, RejectsMalformedAutofillProjection) {
  std::vector<autofill::FormData> forms;
  EXPECT_FALSE(BuildAutofillFormsFromJson(
      R"json([{"rendererId":"not-an-id","fields":[]}])json",
      GURL("https://example.test/"), &forms));
}

}  // namespace
}  // namespace uiai
