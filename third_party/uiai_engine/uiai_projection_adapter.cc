// Copyright 2026
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "third_party/uiai_engine/uiai_projection_adapter.h"

#include <algorithm>
#include <cmath>
#include <cstdint>
#include <limits>
#include <map>
#include <optional>
#include <set>
#include <string>
#include <string_view>
#include <utility>
#include <vector>

#include "base/json/json_reader.h"
#include "base/strings/utf_string_conversions.h"
#include "base/values.h"
#include "components/autofill/core/common/form_field_data.h"
#include "ui/accessibility/ax_enums.mojom.h"
#include "ui/accessibility/ax_node_data.h"
#include "ui/accessibility/ax_node_id_forward.h"
#include "ui/gfx/geometry/rect_f.h"

namespace uiai {
namespace {

const base::Value::Dict* ParseDict(std::string_view json,
                                   std::optional<base::Value>* storage) {
  *storage = base::JSONReader::Read(json);
  if (!storage->has_value())
    return nullptr;
  return storage->value().GetIfDict();
}

std::optional<uint32_t> FindU32(const base::Value::Dict& dict,
                                std::string_view key) {
  const std::optional<int> value = dict.FindInt(key);
  if (!value || *value < 0)
    return std::nullopt;
  return static_cast<uint32_t>(*value);
}

double FindNumber(const base::Value::Dict& dict,
                  std::string_view key,
                  double fallback = 0.0) {
  if (std::optional<double> value = dict.FindDouble(key))
    return *value;
  if (std::optional<int> value = dict.FindInt(key))
    return static_cast<double>(*value);
  return fallback;
}

bool FindBool(const base::Value::Dict& dict,
              std::string_view key,
              bool fallback = false) {
  return dict.FindBool(key).value_or(fallback);
}

const std::string* FindString(const base::Value::Dict& dict,
                              std::string_view key) {
  return dict.FindString(key);
}

std::optional<ax::mojom::Role> ParseAXRole(std::string_view role) {
  if (role == "rootWebArea") return ax::mojom::Role::kRootWebArea;
  if (role == "genericContainer") return ax::mojom::Role::kGenericContainer;
  if (role == "main") return ax::mojom::Role::kMain;
  if (role == "navigation") return ax::mojom::Role::kNavigation;
  if (role == "article") return ax::mojom::Role::kArticle;
  if (role == "heading") return ax::mojom::Role::kHeading;
  if (role == "button") return ax::mojom::Role::kButton;
  if (role == "textField") return ax::mojom::Role::kTextField;
  if (role == "checkBox") return ax::mojom::Role::kCheckBox;
  if (role == "image") return ax::mojom::Role::kImage;
  if (role == "link") return ax::mojom::Role::kLink;
  if (role == "form") return ax::mojom::Role::kForm;
  if (role == "staticText") return ax::mojom::Role::kStaticText;
  if (role == "banner") return ax::mojom::Role::kBanner;
  if (role == "contentInfo") return ax::mojom::Role::kContentInfo;
  if (role == "list") return ax::mojom::Role::kList;
  if (role == "listItem") return ax::mojom::Role::kListItem;
  return std::nullopt;
}

std::optional<autofill::FormControlType> ParseFormControlType(
    std::string_view type) {
  if (type == "text") return autofill::FormControlType::kInputText;
  if (type == "email") return autofill::FormControlType::kInputEmail;
  if (type == "password") return autofill::FormControlType::kInputPassword;
  if (type == "number") return autofill::FormControlType::kInputNumber;
  if (type == "search") return autofill::FormControlType::kInputSearch;
  return std::nullopt;
}

bool ReadRect(const base::Value::Dict& dict, gfx::RectF* rect) {
  const double x = FindNumber(dict, "x", std::numeric_limits<double>::quiet_NaN());
  const double y = FindNumber(dict, "y", std::numeric_limits<double>::quiet_NaN());
  const double width =
      FindNumber(dict, "width", std::numeric_limits<double>::quiet_NaN());
  const double height =
      FindNumber(dict, "height", std::numeric_limits<double>::quiet_NaN());
  if (!std::isfinite(x) || !std::isfinite(y) || !std::isfinite(width) ||
      !std::isfinite(height) || width < 0.0 || height < 0.0 ||
      std::abs(x) > std::numeric_limits<float>::max() ||
      std::abs(y) > std::numeric_limits<float>::max() ||
      width > std::numeric_limits<float>::max() ||
      height > std::numeric_limits<float>::max()) {
    return false;
  }
  *rect = gfx::RectF(static_cast<float>(x), static_cast<float>(y),
                     static_cast<float>(width), static_cast<float>(height));
  return true;
}

}  // namespace

bool BuildAXTreeUpdateFromJson(std::string_view json,
                               ui::AXTreeUpdate* update) {
  if (!update)
    return false;

  std::optional<base::Value> storage;
  const base::Value::Dict* root = ParseDict(json, &storage);
  if (!root)
    return false;

  const std::optional<int> root_id = root->FindInt("rootId");
  const base::Value::List* nodes = root->FindList("nodes");
  if (!root_id || *root_id <= 0 || !nodes || nodes->empty())
    return false;

  ui::AXTreeUpdate candidate;
  candidate.root_id = *root_id;
  candidate.has_tree_data = true;
  std::optional<ui::AXNodeID> focused_node;
  std::vector<ui::AXNodeID> emitted_ids;
  emitted_ids.reserve(nodes->size());

  for (const base::Value& entry : *nodes) {
    const base::Value::Dict* node = entry.GetIfDict();
    if (!node)
      return false;
    const std::optional<int> id = node->FindInt("id");
    const std::string* role_name = FindString(*node, "role");
    const std::string* name = FindString(*node, "name");
    const base::Value::List* child_ids = node->FindList("childIds");
    const base::Value::Dict* bounds_dict = node->FindDict("bounds");
    if (!id || *id <= 0 || !role_name || !name || !child_ids || !bounds_dict)
      return false;

    const std::optional<ax::mojom::Role> role = ParseAXRole(*role_name);
    if (!role)
      return false;

    ui::AXNodeData data;
    data.id = *id;
    data.role = *role;
    if (name->empty()) {
      data.SetNameExplicitlyEmpty();
    } else {
      data.SetNameChecked(*name);
    }

    if (const std::string* value = FindString(*node, "value"))
      data.SetValue(*value);

    if (const std::optional<int> level = node->FindInt("hierarchicalLevel"))
      data.AddIntAttribute(ax::mojom::IntAttribute::kHierarchicalLevel, *level);

    if (FindBool(*node, "disabled"))
      data.SetRestriction(ax::mojom::Restriction::kDisabled);
    if (FindBool(*node, "checked"))
      data.SetCheckedState(ax::mojom::CheckedState::kTrue);
    if (FindBool(*node, "invalid"))
      data.SetInvalidState(ax::mojom::InvalidState::kTrue);
    if (FindBool(*node, "focused")) {
      if (focused_node.has_value())
        return false;
      focused_node = *id;
    }

    gfx::RectF bounds;
    if (!ReadRect(*bounds_dict, &bounds))
      return false;
    data.relative_bounds.bounds = bounds;
    if (const std::optional<int> parent_id = node->FindInt("parentId"))
      data.relative_bounds.offset_container_id = *parent_id;

    for (const base::Value& child : *child_ids) {
      const std::optional<int> child_id = child.GetIfInt();
      if (!child_id || *child_id <= 0)
        return false;
      data.child_ids.push_back(*child_id);
    }

    emitted_ids.push_back(data.id);
    candidate.nodes.push_back(std::move(data));
  }

  if (candidate.nodes.front().id != candidate.root_id ||
      candidate.nodes.front().role != ax::mojom::Role::kRootWebArea) {
    return false;
  }
  if (focused_node)
    candidate.tree_data.focus_id = *focused_node;

  // AXTreeUpdate is consumed as a complete atomic tree. Verify ids and child
  // references before handing the result to the AXTree implementation.
  std::vector<ui::AXNodeID> sorted_ids = emitted_ids;
  std::sort(sorted_ids.begin(), sorted_ids.end());
  if (std::adjacent_find(sorted_ids.begin(), sorted_ids.end()) !=
      sorted_ids.end()) {
    return false;
  }
  std::map<ui::AXNodeID, ui::AXNodeID> parent_by_child;
  for (const ui::AXNodeData& node : candidate.nodes) {
    for (ui::AXNodeID child_id : node.child_ids) {
      if (!std::binary_search(sorted_ids.begin(), sorted_ids.end(), child_id))
        return false;
      if (!parent_by_child.emplace(child_id, node.id).second)
        return false;
    }
  }

  // Every non-root node must have exactly the parent declared in parentId.
  // Walking the parent chain from every node also rules out disconnected
  // islands and cycles before the update reaches ui::AXTree.
  for (const base::Value& entry : *nodes) {
    const base::Value::Dict* node = entry.GetIfDict();
    if (!node)
      return false;
    const std::optional<int> id = node->FindInt("id");
    if (!id)
      return false;
    const std::optional<int> declared_parent = node->FindInt("parentId");
    if (*id == candidate.root_id) {
      if (declared_parent || parent_by_child.contains(*id))
        return false;
      continue;
    }
    const auto parent = parent_by_child.find(*id);
    if (!declared_parent || parent == parent_by_child.end() ||
        *declared_parent != parent->second) {
      return false;
    }

    std::set<ui::AXNodeID> visited;
    ui::AXNodeID current = *id;
    while (current != candidate.root_id) {
      if (!visited.insert(current).second)
        return false;
      const auto ancestor = parent_by_child.find(current);
      if (ancestor == parent_by_child.end())
        return false;
      current = ancestor->second;
    }
  }

  *update = std::move(candidate);
  return true;
}

bool BuildAutofillFormsFromJson(std::string_view json,
                                const GURL& document_url,
                                std::vector<autofill::FormData>* forms) {
  if (!forms || !document_url.is_valid())
    return false;

  std::optional<base::Value> storage = base::JSONReader::Read(json);
  if (!storage || !storage->is_list())
    return false;

  std::vector<autofill::FormData> candidate;
  for (const base::Value& entry : storage->GetList()) {
    const base::Value::Dict* form_dict = entry.GetIfDict();
    if (!form_dict)
      return false;

    const std::optional<uint32_t> renderer_id =
        FindU32(*form_dict, "rendererId");
    const base::Value::List* fields = form_dict->FindList("fields");
    if (!renderer_id || !fields)
      return false;

    autofill::FormData form;
    const std::string* form_id = FindString(*form_dict, "id");
    const std::string* form_name = FindString(*form_dict, "name");
    const std::string* action = FindString(*form_dict, "action");
    form.set_renderer_id(autofill::FormRendererId(*renderer_id));
    form.set_id_attribute(base::UTF8ToUTF16(form_id ? *form_id : std::string()));
    form.set_name_attribute(
        base::UTF8ToUTF16(form_name ? *form_name : std::string()));
    form.set_name(base::UTF8ToUTF16(form_name ? *form_name : std::string()));
    form.set_url(document_url);
    form.set_full_url(document_url);

    const bool action_is_empty = !action || action->empty();
    form.set_is_action_empty(action_is_empty);
    if (!action_is_empty) {
      const GURL resolved_action = document_url.Resolve(*action);
      if (!resolved_action.is_valid())
        return false;
      form.set_action(resolved_action);
    } else {
      form.set_action(document_url);
    }

    std::vector<autofill::FormFieldData> projected_fields;
    for (const base::Value& field_entry : *fields) {
      const base::Value::Dict* field_dict = field_entry.GetIfDict();
      if (!field_dict)
        return false;
      const std::optional<uint32_t> field_id =
          FindU32(*field_dict, "rendererId");
      const std::string* input_kind = FindString(*field_dict, "inputKind");
      if (!field_id || !input_kind)
        return false;

      const std::optional<autofill::FormControlType> control_type =
          ParseFormControlType(*input_kind);
      // The public Autofill Mojo enum has no active checkbox type. Keep such
      // controls in the Rust form projection; do not mislabel them as text.
      if (!control_type)
        continue;

      autofill::FormFieldData field;
      const std::string* id = FindString(*field_dict, "id");
      const std::string* name = FindString(*field_dict, "name");
      const std::string* placeholder = FindString(*field_dict, "placeholder");
      const std::string* value = FindString(*field_dict, "value");
      const std::string* autocomplete = FindString(*field_dict, "autocomplete");
      const std::optional<bool> disabled = field_dict->FindBool("disabled");
      const base::Value::Dict* bounds_dict = field_dict->FindDict("bounds");

      field.set_renderer_id(
          autofill::FieldRendererId(*field_id));
      field.set_host_form_id(form.renderer_id());
      field.set_id_attribute(base::UTF8ToUTF16(id ? *id : std::string()));
      field.set_name_attribute(base::UTF8ToUTF16(name ? *name : std::string()));
      field.set_name(base::UTF8ToUTF16(name ? *name : std::string()));
      field.set_form_control_type(*control_type);
      field.set_value(base::UTF8ToUTF16(value ? *value : std::string()));
      field.set_placeholder_attribute(
          base::UTF8ToUTF16(placeholder ? *placeholder : std::string()));
      field.set_autocomplete_attribute(autocomplete ? *autocomplete : std::string());
      field.set_should_autocomplete(!autocomplete || *autocomplete != "off");

      const bool is_disabled = disabled.value_or(false);
      field.set_is_enabled(!is_disabled);
      field.set_is_focusable(!is_disabled);
      field.set_is_visible(true);
      if (bounds_dict) {
        gfx::RectF bounds;
        if (!ReadRect(*bounds_dict, &bounds))
          return false;
        field.set_bounds(bounds);
        field.set_is_visible(bounds.width() > 0.0f && bounds.height() > 0.0f);
      }
      projected_fields.push_back(std::move(field));
    }

    form.set_fields(std::move(projected_fields));
    candidate.push_back(std::move(form));
  }

  *forms = std::move(candidate);
  return true;
}

}  // namespace uiai
