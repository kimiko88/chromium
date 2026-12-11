// Copyright 2026
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

use std::collections::BTreeMap;

use ui_ai_lang::chromium_bridge::{
    DeoptReason, HydratedSnapshot, HydratedSnapshotCache, HydratedSnapshotKey,
    HydrationStabilityTracker, PreservedPageState, SitePolicyCache,
    UiAiMode, UiAiModeStateMachine, snapshot_hydrated_scene,
};
use ui_ai_lang::hybrid_scene::{compute_layout_hybrid, HybridScene};
use ui_ai_lang::layout::{Constraints, LayoutResult};
use ui_ai_lang::paint_emitter::{
    emit_paint_ops, emit_paint_ops_with_signals, PaintStream,
};
use ui_ai_lang::sgbin::SceneGraphView;

#[cxx::bridge(namespace = "uiai")]
mod ffi {
    struct NavigationDecision {
        mode: u32,
        reason: u32,
        issue_count: u32,
    }

    struct DeoptResult {
        requested: bool,
        reason: u32,
        preserved_state_json: String,
    }

    struct PaintBuffers {
        ops: Vec<u8>,
        data: Vec<u8>,
        record_size: u32,
        content_width: f32,
        content_height: f32,
    }

    struct SignalOverride {
        index: u32,
        value: f32,
    }

    extern "Rust" {
        type EngineHost;

        fn create_engine_host() -> Box<EngineHost>;
        fn decide_navigation(
            host: &mut EngineHost,
            document_token: &str,
            mime: &str,
            origin: &str,
            pathname: &str,
            engine_enabled: bool,
            force_deopt_count: i32,
            now_ms: u64,
        ) -> NavigationDecision;
        fn observe_shared_flags(
            host: &mut EngineHost,
            document_token: &str,
            shared_flags: &[u32],
            now_ms: u64,
            preserved_state_json: &str,
        ) -> DeoptResult;
        fn reset_navigation(
            host: &mut EngineHost,
            document_token: &str,
            origin: &str,
            pathname: &str,
        );
        fn policy_cache_encode(host: &EngineHost) -> Vec<u8>;
        fn policy_cache_load(host: &mut EngineHost, bytes: &[u8], now_ms: u64) -> Result<()>;
        fn compile_native_source(source: &str) -> Result<Vec<u8>>;
        fn validate_sgbin(bytes: &[u8]) -> bool;
        fn snapshot_sgbin(effective_sgbin: &[u8]) -> Result<Vec<u8>>;
        fn emit_paint(
            sgbin: &[u8],
            viewport_width: f32,
            viewport_height: f32,
        ) -> Result<PaintBuffers>;
        fn prepare_frame(
            host: &mut EngineHost,
            document_token: &str,
            effective_sgbin: &[u8],
            viewport_width: f32,
            viewport_height: f32,
        ) -> Result<PaintBuffers>;
        fn emit_compositor_update(
            host: &EngineHost,
            document_token: &str,
            signal_overrides: &[SignalOverride],
        ) -> Result<PaintBuffers>;
        fn cache_hydrated_snapshot(
            host: &mut EngineHost,
            partition_key: &str,
            pathname: &str,
            bytes: &[u8],
            created_at_ms: u64,
            scene_fingerprint: u64,
        );
        fn get_hydrated_snapshot(
            host: &EngineHost,
            partition_key: &str,
            pathname: &str,
        ) -> Vec<u8>;
        fn observe_hydration_tree(
            host: &mut EngineHost,
            document_token: &str,
            fingerprint: u64,
            now_ms: u64,
        ) -> bool;
        fn observe_request_idle(
            host: &mut EngineHost,
            document_token: &str,
        );
        fn is_hydrated(
            host: &EngineHost,
            document_token: &str,
            now_ms: u64,
        ) -> bool;
    }
}

struct CachedFrame {
    sgbin: Vec<u8>,
    layout: LayoutResult,
}

pub struct EngineHost {
    policy_cache: SitePolicyCache,
    documents: BTreeMap<String, UiAiModeStateMachine>,
    snapshots: HydratedSnapshotCache,
    hydration: BTreeMap<String, HydrationStabilityTracker>,
    frames: BTreeMap<String, CachedFrame>,
}

pub fn create_engine_host() -> Box<EngineHost> {
    Box::new(EngineHost {
        policy_cache: SitePolicyCache::new(),
        documents: BTreeMap::new(),
        snapshots: HydratedSnapshotCache::default(),
        hydration: BTreeMap::new(),
        frames: BTreeMap::new(),
    })
}

fn reason_code(reason: &DeoptReason) -> (u32, u32) {
    match reason {
        DeoptReason::PreferBlinkRecent => (1, 0),
        DeoptReason::FeatureDisabled => (2, 0),
        DeoptReason::ForceDeopt { issue_count } => (3, *issue_count as u32),
        DeoptReason::RuntimeTrap => (4, 0),
        DeoptReason::InvalidSgbin => (5, 0),
        DeoptReason::UnsupportedMime(_) => (6, 0),
        DeoptReason::ConversionFailed => (7, 0),
        DeoptReason::RendererCapabilityMissing => (8, 0),
    }
}

fn mode_decision(mode: &UiAiMode) -> ffi::NavigationDecision {
    match mode {
        UiAiMode::Probing => ffi::NavigationDecision { mode: 0, reason: 0, issue_count: 0 },
        UiAiMode::SgbinFastPath => ffi::NavigationDecision { mode: 1, reason: 0, issue_count: 0 },
        UiAiMode::BlinkFallback(reason) => {
            let (reason, issue_count) = reason_code(reason);
            ffi::NavigationDecision { mode: 2, reason, issue_count }
        }
    }
}

fn decide_navigation(
    host: &mut EngineHost,
    document_token: &str,
    mime: &str,
    origin: &str,
    pathname: &str,
    engine_enabled: bool,
    force_deopt_count: i32,
    now_ms: u64,
) -> ffi::NavigationDecision {
    let machine = host.documents.entry(document_token.to_owned())
        .or_insert_with(|| UiAiModeStateMachine::new(origin, pathname));
    let force_count = (force_deopt_count >= 0).then_some(force_deopt_count as usize);
    let mode = machine.decide_with_force_deopt_count(
        mime, engine_enabled, force_count, &mut host.policy_cache, now_ms,
    ).clone();
    mode_decision(&mode)
}

fn observe_shared_flags(
    host: &mut EngineHost,
    document_token: &str,
    shared_flags: &[u32],
    now_ms: u64,
    preserved_state_json: &str,
) -> ffi::DeoptResult {
    let Some(machine) = host.documents.get_mut(document_token) else {
        return ffi::DeoptResult {
            requested: false, reason: 0, preserved_state_json: String::new(),
        };
    };
    let transition = machine.observe_shared_flags(
        shared_flags, &mut host.policy_cache, now_ms, PreservedPageState::default(),
    );
    match transition {
        Some(transition) => ffi::DeoptResult {
            requested: true,
            reason: reason_code(&transition.reason).0,
            // Form/scroll/selection state is captured and serialized by Blink.
            // Echo it unchanged so the host can restore it after Blink resumes.
            preserved_state_json: preserved_state_json.to_owned(),
        },
        None => ffi::DeoptResult {
            requested: false, reason: 0, preserved_state_json: String::new(),
        },
    }
}

fn reset_navigation(
    host: &mut EngineHost,
    document_token: &str,
    origin: &str,
    pathname: &str,
) {
    host.documents.insert(document_token.to_owned(),
        UiAiModeStateMachine::new(origin, pathname));
    host.hydration.remove(document_token);
}

fn policy_cache_encode(host: &EngineHost) -> Vec<u8> {
    host.policy_cache.encode()
}

fn policy_cache_load(
    host: &mut EngineHost,
    bytes: &[u8],
    now_ms: u64,
) -> Result<(), String> {
    host.policy_cache = SitePolicyCache::decode(bytes, now_ms)
        .map_err(|error| format!("{error:?}"))?;
    Ok(())
}

fn compile_native_source(source: &str) -> Result<Vec<u8>, String> {
    let parsed = ui_ai_lang::parse_and_check(source)
        .map_err(|error| format!("UI-AI source rejected: {error:?}"))?;
    ui_ai_lang::sgbin_writer::write_sgbin(&parsed.document)
        .map_err(|error| format!("SGBIN compilation failed: {error:?}"))
}

fn validate_sgbin(bytes: &[u8]) -> bool {
    SceneGraphView::parse_zero_copy(bytes).is_ok()
}

fn snapshot_sgbin(effective_sgbin: &[u8]) -> Result<Vec<u8>, String> {
    let view = SceneGraphView::parse_zero_copy(effective_sgbin)
        .map_err(|error| format!("{error:?}"))?;
    let scene = HybridScene::new(view);
    snapshot_hydrated_scene(&scene).map_err(|error| format!("{error:?}"))
}

fn emit_paint(
    sgbin: &[u8],
    viewport_width: f32,
    viewport_height: f32,
) -> Result<ffi::PaintBuffers, String> {
    let view = SceneGraphView::parse_zero_copy(sgbin)
        .map_err(|error| format!("{error:?}"))?;
    let scene = HybridScene::new(view);
    let constraints = Constraints::new(0.0, viewport_width, 0.0, viewport_height)
        .map_err(|error| format!("{error:?}"))?;
    // Even a flattened SGBIN is laid out through the hybrid-scene adapter.
    // Hydration overlays are flattened before this boundary; the adapter
    // remains the single layout entrypoint for viewport and paginated output.
    let layout = compute_layout_hybrid(&scene, constraints)
        .map_err(|error| format!("{error:?}"))?;
    let mut stream = PaintStream::with_capacity(
        scene.base().nodes().len().saturating_mul(3), sgbin.len() / 4,
    );
    emit_paint_ops(scene.base(), &layout, &mut stream)
        .map_err(|error| format!("{error:?}"))?;
    let content_width = layout.boxes.first().map(|bounds| bounds.width)
        .unwrap_or(viewport_width);
    let content_height = layout.boxes.first().map(|bounds| bounds.height)
        .unwrap_or(viewport_height);
    Ok(ffi::PaintBuffers {
        ops: stream.op_bytes,
        data: stream.data,
        record_size: 100,
        content_width,
        content_height,
    })
}

fn prepare_frame(
    host: &mut EngineHost,
    document_token: &str,
    effective_sgbin: &[u8],
    viewport_width: f32,
    viewport_height: f32,
) -> Result<ffi::PaintBuffers, String> {
    let owned_sgbin = effective_sgbin.to_vec();
    let view = SceneGraphView::parse_zero_copy(&owned_sgbin)
        .map_err(|error| format!("{error:?}"))?;
    let scene = HybridScene::new(view);
    let constraints = Constraints::new(0.0, viewport_width, 0.0, viewport_height)
        .map_err(|error| format!("{error:?}"))?;
    let layout = compute_layout_hybrid(&scene, constraints)
        .map_err(|error| format!("{error:?}"))?;

    let mut stream = PaintStream::with_capacity(
        scene.base().nodes().len().saturating_mul(3), owned_sgbin.len() / 4,
    );
    emit_paint_ops(scene.base(), &layout, &mut stream)
        .map_err(|error| format!("{error:?}"))?;

    host.frames.insert(document_token.to_owned(), CachedFrame {
        sgbin: owned_sgbin,
        layout,
    });
    let content_width = layout.boxes.first().map(|bounds| bounds.width)
        .unwrap_or(viewport_width);
    let content_height = layout.boxes.first().map(|bounds| bounds.height)
        .unwrap_or(viewport_height);
    Ok(ffi::PaintBuffers {
        ops: stream.op_bytes,
        data: stream.data,
        record_size: 100,
        content_width,
        content_height,
    })
}

fn emit_compositor_update(
    host: &EngineHost,
    document_token: &str,
    signal_overrides: &[ffi::SignalOverride],
) -> Result<ffi::PaintBuffers, String> {
    let frame = host.frames.get(document_token)
        .ok_or_else(|| format!("no prepared UI-AI frame for {document_token}"))?;
    let view = SceneGraphView::parse_zero_copy(&frame.sgbin)
        .map_err(|error| format!("{error:?}"))?;
    let overrides: Vec<(u32, f32)> = signal_overrides.iter()
        .map(|override_value| (override_value.index, override_value.value))
        .collect();
    let mut stream = PaintStream::with_capacity(
        view.nodes().len().saturating_mul(3), frame.sgbin.len() / 4,
    );
    emit_paint_ops_with_signals(&view, &frame.layout, &mut stream, &overrides)
        .map_err(|error| format!("{error:?}"))?;
    let content_width = frame.layout.boxes.first().map(|bounds| bounds.width)
        .unwrap_or(0.0);
    let content_height = frame.layout.boxes.first().map(|bounds| bounds.height)
        .unwrap_or(0.0);
    Ok(ffi::PaintBuffers {
        ops: stream.op_bytes,
        data: stream.data,
        record_size: 100,
        content_width,
        content_height,
    })
}

fn cache_hydrated_snapshot(
    host: &mut EngineHost,
    partition_key: &str,
    pathname: &str,
    bytes: &[u8],
    created_at_ms: u64,
    scene_fingerprint: u64,
) {
    host.snapshots.insert(HydratedSnapshot {
        key: HydratedSnapshotKey {
            partition_key: partition_key.to_owned(),
            pathname: pathname.trim().to_owned(),
        },
        bytes: bytes.to_vec(),
        created_at_ms,
        scene_fingerprint,
    });
}

fn get_hydrated_snapshot(
    host: &EngineHost,
    partition_key: &str,
    pathname: &str,
) -> Vec<u8> {
    host.snapshots.get(partition_key, pathname)
        .map(|snapshot| snapshot.bytes.clone())
        .unwrap_or_default()
}

fn observe_hydration_tree(
    host: &mut EngineHost,
    document_token: &str,
    fingerprint: u64,
    now_ms: u64,
) -> bool {
    host.hydration.entry(document_token.to_owned())
        .or_default().observe_tree(fingerprint, now_ms)
}

fn observe_request_idle(host: &mut EngineHost, document_token: &str) {
    host.hydration.entry(document_token.to_owned())
        .or_default().observe_request_idle_callback();
}

fn is_hydrated(host: &EngineHost, document_token: &str, now_ms: u64) -> bool {
    host.hydration.get(document_token)
        .is_some_and(|tracker| tracker.is_hydrated(now_ms))
}
