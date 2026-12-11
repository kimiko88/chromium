// Copyright 2026
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#ifndef THIRD_PARTY_UIAI_ENGINE_UIAI_PROJECTION_ADAPTER_H_
#define THIRD_PARTY_UIAI_ENGINE_UIAI_PROJECTION_ADAPTER_H_

#include <string_view>
#include <vector>

#include "components/autofill/core/common/form_data.h"
#include "ui/accessibility/ax_tree_update.h"
#include "url/gurl.h"

namespace uiai {

// Converts safe Rust AXTreeUpdateProjection JSON into Chromium's native
// AXTreeUpdate. This adapter has no Blink dependency.
bool BuildAXTreeUpdateFromJson(std::string_view json,
                               ui::AXTreeUpdate* update);

// Converts the JSON array from ProjectionSnapshot::extract_form_data_json()
// into Autofill's public FormData/FormFieldData types. document_url resolves
// relative action URLs. Renderer ids are projection-local and must not be
// treated as cross-frame or security identities.
//
// "required" remains in the Rust projection because FormFieldData currently
// has no required member. Checkbox fields are retained in Rust but omitted
// from FormData because Autofill's Mojo FormControlType no longer exposes an
// active checkbox enumerator.
bool BuildAutofillFormsFromJson(std::string_view json,
                                const GURL& document_url,
                                std::vector<autofill::FormData>* forms);

}  // namespace uiai

#endif  // THIRD_PARTY_UIAI_ENGINE_UIAI_PROJECTION_ADAPTER_H_
