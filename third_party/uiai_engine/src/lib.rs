// Copyright 2026
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

// CXX is the only unsafe-enabled boundary crate. The actual UI-AI language,
// SGBIN, hybrid scene, layout and paint-emitter core is separately forbids-unsafe.
#![allow(unsafe_code)]

chromium::import! {
    "//components/ui_ai_lang:ui_ai_lang";
}

pub mod chromium_bridge;
