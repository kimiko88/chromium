// Copyright 2026
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

// This crate is the sole CXX boundary for the UI-AI Blink integration.
// The core converter itself is a separate safe Rust crate with forbid(unsafe_code).

#![allow(unsafe_code)]

chromium::import! {
    "//components/ui_ai_lang:ui_ai_lang";
}

#[cxx::bridge(namespace = "blink::ui_ai")]
mod ffi {
    struct ConversionResult {
        status: u32,
        deopt_score: u32,
        sgbin: Vec<u8>,
        diagnostics: String,
    }

    extern "Rust" {
        fn convert_snapshot(snapshot: &[u8]) -> ConversionResult;
    }
}

fn convert_snapshot(snapshot: &[u8]) -> ffi::ConversionResult {
    match ui_ai_lang::blink_wire::convert_blink_snapshot_wire(snapshot) {
        Ok(result) => ffi::ConversionResult {
            status: result.status,
            deopt_score: result.converted.deopt_score,
            sgbin: result.converted.sgbin,
            diagnostics: result.diagnostics,
        },
        Err(error) => ffi::ConversionResult {
            status: 2,
            deopt_score: 0,
            sgbin: Vec::new(),
            diagnostics: format!("Blink snapshot conversion rejected: {error:?}"),
        },
    }
}
