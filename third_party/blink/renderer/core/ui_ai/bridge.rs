// Copyright 2026
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

// The sole unsafe-enabled crate for the UI-AI CXX boundary. The runtime and
// converter libraries imported below remain #![forbid(unsafe_code)].

#![allow(unsafe_code)]

use std::collections::BTreeMap;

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

    struct RuntimeFrameResult {
        dirty_flag: u8,
        layout_generation: u64,
        scene_updates_json: String,
        events_json: String,
    }

    struct RuntimePaintFrame {
        ops: Vec<u8>,
        data: Vec<u8>,
        record_size: u32,
        content_width: f32,
        content_height: f32,
        generation: u64,
    }

    struct RuntimeCdpResult {
        response_json: String,
        ops: Vec<u8>,
        data: Vec<u8>,
        record_size: u32,
    }

    extern "Rust" {
        type UiAiRuntime;

        fn convert_snapshot(snapshot: &[u8]) -> ConversionResult;

        fn create_native_runtime(
            source: &str,
            viewport_width: f32,
            viewport_height: f32,
        ) -> Result<Box<UiAiRuntime>>;
        fn create_legacy_runtime(
            snapshot: &[u8],
            viewport_width: f32,
            viewport_height: f32,
        ) -> Result<Box<UiAiRuntime>>;

        fn runtime_requires_blink_fallback(runtime: &UiAiRuntime) -> bool;
        fn runtime_validate_autofill_targets(
            runtime: &UiAiRuntime,
            node_indices: &[u32],
        ) -> bool;
        fn runtime_apply_autofill(
            runtime: &mut UiAiRuntime,
            node_indices: &[u32],
            values_utf8: &str,
            byte_offsets: &[u32],
        ) -> Result<()>;
        fn runtime_signal_get(runtime: &UiAiRuntime, name: &str) -> String;
        fn runtime_signal_set(runtime: &mut UiAiRuntime, name: &str, value: &str) -> Result<()>;
        fn runtime_get_box(runtime: &UiAiRuntime, id: &str) -> String;
        fn runtime_get_box_for_node(runtime: &UiAiRuntime, node_idx: u32) -> String;
        fn runtime_resolve_id(runtime: &UiAiRuntime, id: &str) -> i64;
        fn runtime_resolve_unique_attribute(
            runtime: &UiAiRuntime,
            name: &str,
            value: &str,
        ) -> i64;
        fn runtime_get_node_info(runtime: &UiAiRuntime, node_idx: u32) -> String;
        fn runtime_get_text(runtime: &UiAiRuntime, node_idx: u32) -> String;
        fn runtime_get_value(runtime: &UiAiRuntime, node_idx: u32) -> String;
        fn runtime_get_attribute(runtime: &UiAiRuntime, node_idx: u32, name: &str) -> String;
        fn runtime_get_property(runtime: &UiAiRuntime, node_idx: u32, property: &str) -> String;
        fn runtime_query_attribute(runtime: &UiAiRuntime, name: &str, value: &str) -> String;
        fn runtime_has_class(runtime: &UiAiRuntime, node_idx: u32, class_name: &str) -> bool;

        fn runtime_queue_text(runtime: &mut UiAiRuntime, node_idx: u32, value: &str) -> Result<()>;
        fn runtime_queue_value(runtime: &mut UiAiRuntime, node_idx: u32, value: &str) -> Result<()>;
        fn runtime_queue_property(
            runtime: &mut UiAiRuntime,
            node_idx: u32,
            property: &str,
            value: &str,
        ) -> Result<()>;
        fn runtime_toggle_class(
            runtime: &mut UiAiRuntime,
            node_idx: u32,
            class_name: &str,
            force: i8,
        ) -> Result<()>;
        fn runtime_set_text_metrics(
            runtime: &mut UiAiRuntime,
            node_idx: u32,
            width: f32,
            height: f32,
        ) -> Result<()>;

        fn runtime_dispatch_pointer(
            runtime: &mut UiAiRuntime,
            x: f32,
            y: f32,
            kind: &str,
        ) -> String;
        fn runtime_dispatch_input(runtime: &mut UiAiRuntime, node_idx: u32, value: &str) -> Result<()>;
        fn runtime_dispatch_change(runtime: &mut UiAiRuntime, node_idx: u32, value: &str) -> Result<()>;
        fn runtime_dispatch_submit(runtime: &mut UiAiRuntime, node_idx: u32) -> Result<()>;
        fn runtime_commit_batch(runtime: &mut UiAiRuntime) -> Result<RuntimeFrameResult>;
        fn runtime_emit_paint(runtime: &UiAiRuntime) -> Result<RuntimePaintFrame>;
        fn runtime_ax_tree_json(runtime: &UiAiRuntime) -> Result<String>;
        fn runtime_find_text(
            runtime: &UiAiRuntime,
            query: &str,
            case_sensitive: bool,
        ) -> Result<String>;
        fn runtime_copy_selection(
            runtime: &UiAiRuntime,
            start_x: f32,
            start_y: f32,
            end_x: f32,
            end_y: f32,
        ) -> String;
        fn runtime_selection_paint(
            runtime: &UiAiRuntime,
            start_x: f32,
            start_y: f32,
            end_x: f32,
            end_y: f32,
            color: u32,
        ) -> Result<RuntimePaintFrame>;
        fn runtime_translatable_units_json(runtime: &UiAiRuntime) -> Result<String>;
        fn runtime_queue_translations(
            runtime: &mut UiAiRuntime,
            node_indices: &[u32],
            translations_utf8: &str,
            byte_offsets: &[u32],
        ) -> Result<()>;
        fn runtime_autofill_forms_json(runtime: &UiAiRuntime) -> Result<String>;
        fn runtime_handle_cdp_command(
            runtime: &mut UiAiRuntime,
            method: &str,
            params_json: &str,
        ) -> Result<RuntimeCdpResult>;
        fn runtime_paint_generation(runtime: &UiAiRuntime) -> u64;
        fn runtime_update_viewport(
            runtime: &mut UiAiRuntime,
            width: f32,
            height: f32,
        ) -> Result<()>;
        fn runtime_drain_events(runtime: &mut UiAiRuntime) -> String;
    }
}

pub struct UiAiRuntime {
    state: ui_ai_lang::js_bridge::RuntimeState,
    text_metrics: BTreeMap<usize, (f32, f32)>,
    requires_blink_fallback: bool,
}

fn constraints(width: f32, height: f32) -> Result<ui_ai_lang::layout::Constraints, String> {
    ui_ai_lang::layout::Constraints::new(0.0, width, 0.0, height)
        .map_err(|error| format!("invalid UI-AI viewport constraints: {error:?}"))
}

fn error_string(error: impl std::fmt::Debug) -> String {
    format!("{error:?}")
}

fn create_native_runtime(
    source: &str,
    viewport_width: f32,
    viewport_height: f32,
) -> Result<Box<UiAiRuntime>, String> {
    let parsed = ui_ai_lang::parser::parse(source)
        .map_err(|error| format!("UI-AI parse error: {error:?}"))?;
    ui_ai_lang::parser::check(parsed.clone())
        .map_err(|error| format!("UI-AI type error: {error:?}"))?;
    let state = ui_ai_lang::js_bridge::RuntimeState::from_native(
        parsed,
        constraints(viewport_width, viewport_height)?,
    ).map_err(error_string)?;
    Ok(Box::new(UiAiRuntime {
        state,
        text_metrics: BTreeMap::new(),
        requires_blink_fallback: false,
    }))
}

fn create_legacy_runtime(
    snapshot: &[u8],
    viewport_width: f32,
    viewport_height: f32,
) -> Result<Box<UiAiRuntime>, String> {
    let converted = ui_ai_lang::blink_wire::convert_blink_snapshot_wire(snapshot)
        .map_err(|error| format!("Blink snapshot parse error: {error:?}"))?;
    let requires_blink_fallback = converted.status != 0;
    let state = ui_ai_lang::js_bridge::RuntimeState::from_converted(
        converted.converted,
        constraints(viewport_width, viewport_height)?,
    ).map_err(error_string)?;
    Ok(Box::new(UiAiRuntime {
        state,
        text_metrics: BTreeMap::new(),
        requires_blink_fallback,
    }))
}

fn runtime_requires_blink_fallback(runtime: &UiAiRuntime) -> bool {
    runtime.requires_blink_fallback
}

fn runtime_signal_get(runtime: &UiAiRuntime, name: &str) -> String {
    runtime.state.get_signal(name).map(|value| match value {
        ui_ai_lang::js_bridge::RuntimeValue::Bool(value) => value.to_string(),
        ui_ai_lang::js_bridge::RuntimeValue::F32(value) => value.to_string(),
        ui_ai_lang::js_bridge::RuntimeValue::String(value) => format!("\"{}\"", escape_json(&value)),
    }).unwrap_or_else(|| "null".to_owned())
}

fn runtime_signal_set(runtime: &mut UiAiRuntime, name: &str, value: &str) -> Result<(), String> {
    let current = runtime.state.get_signal(name)
        .ok_or_else(|| format!("unknown UI-AI signal: {name}"))?;
    let value = match current {
        ui_ai_lang::js_bridge::RuntimeValue::Bool(_) => match value {
            "true" | "1" => ui_ai_lang::js_bridge::RuntimeValue::Bool(true),
            "false" | "0" => ui_ai_lang::js_bridge::RuntimeValue::Bool(false),
            _ => return Err(format!("signal {name} requires a boolean")),
        },
        ui_ai_lang::js_bridge::RuntimeValue::F32(_) => {
            let number = value.parse::<f32>().map_err(|_| format!("signal {name} requires f32"))?;
            if !number.is_finite() { return Err(format!("signal {name} must be finite")); }
            ui_ai_lang::js_bridge::RuntimeValue::F32(number)
        }
        ui_ai_lang::js_bridge::RuntimeValue::String(_) =>
            ui_ai_lang::js_bridge::RuntimeValue::String(value.to_owned()),
    };
    runtime.state.queue_set_signal(name, value).map_err(error_string)
}

fn box_json(value: ui_ai_lang::layout::LayoutBox) -> String {
    format!(
        "{{\"x\":{},\"y\":{},\"w\":{},\"h\":{}}}",
        value.x, value.y, value.width, value.height,
    )
}

fn runtime_get_box(runtime: &UiAiRuntime, id: &str) -> String {
    runtime.state.get_box(id).map(box_json)
        .unwrap_or_else(|| "null".to_owned())
}
fn runtime_get_box_for_node(runtime: &UiAiRuntime, node_idx: u32) -> String {
    runtime.state.get_box_for_node(node_idx as usize).map(box_json)
        .unwrap_or_else(|| "null".to_owned())
}
fn runtime_resolve_id(runtime: &UiAiRuntime, id: &str) -> i64 {
    runtime.state.resolve_id(id).map(|value| value as i64).unwrap_or(-1)
}

fn runtime_resolve_unique_attribute(
    runtime: &UiAiRuntime,
    name: &str,
    value: &str,
) -> i64 {
    runtime.state.resolve_unique_legacy_attribute(name, value)
        .map(|index| index as i64)
        .unwrap_or(-1)
}

fn runtime_get_node_info(runtime: &UiAiRuntime, node_idx: u32) -> String {
    let Some(info) = runtime.state.get_node_info(node_idx as usize) else {
        return "null".to_owned();
    };
    format!(
        "{{\"nodeIdx\":{},\"id\":{},\"name\":{},\"tagName\":\"{}\"}}",
        info.node_idx,
        json_option(info.id.as_deref()),
        json_option(info.name.as_deref()),
        escape_json(&info.tag_name),
    )
}
fn runtime_get_text(runtime: &UiAiRuntime, node_idx: u32) -> String {
    runtime.state.get_text(node_idx as usize)
        .map(|value| format!("\"{}\"", escape_json(value)))
        .unwrap_or_else(|| "null".to_owned())
}
fn runtime_get_value(runtime: &UiAiRuntime, node_idx: u32) -> String {
    runtime.state.get_value(node_idx as usize)
        .map(|value| format!("\"{}\"", escape_json(&value)))
        .unwrap_or_else(|| "null".to_owned())
}
fn runtime_get_attribute(runtime: &UiAiRuntime, node_idx: u32, name: &str) -> String {
    runtime.state.get_attribute(node_idx as usize, name)
        .map(|value| format!("\"{}\"", escape_json(&value)))
        .unwrap_or_else(|| "null".to_owned())
}
fn runtime_query_attribute(runtime: &UiAiRuntime, name: &str, value: &str) -> String {
    let nodes = if value.is_empty() {
        runtime.state.find_legacy_attribute_values(name)
    } else {
        runtime.state.find_legacy_attribute(name, value).to_vec()
    };
    format!("[{}]", nodes.iter().map(usize::to_string).collect::<Vec<_>>().join(","))
}
fn runtime_has_class(runtime: &UiAiRuntime, node_idx: u32, class_name: &str) -> bool {
    runtime.state.has_class(node_idx as usize, class_name)
}
fn runtime_get_property(runtime: &UiAiRuntime, node_idx: u32, property: &str) -> String {
    let Some(key) = property_key(property) else { return "null".to_owned(); };
    let Some(value) = runtime.state.get_property_value(node_idx as usize, key) else {
        return "null".to_owned();
    };
    match value {
        ui_ai_lang::js_bridge::RuntimeValue::Bool(value) => value.to_string(),
        ui_ai_lang::js_bridge::RuntimeValue::F32(value) => value.to_string(),
        ui_ai_lang::js_bridge::RuntimeValue::String(value) =>
            format!("\"{}\"", escape_json(&value)),
    }
}

fn runtime_queue_text(runtime: &mut UiAiRuntime, node_idx: u32, value: &str) -> Result<(), String> {
    runtime.state.queue_set_text(node_idx as usize, value).map_err(error_string)
}
fn runtime_queue_value(runtime: &mut UiAiRuntime, node_idx: u32, value: &str) -> Result<(), String> {
    runtime.state.queue_set_value(node_idx as usize, value).map_err(error_string)
}

fn property_key(name: &str) -> Option<ui_ai_lang::PropertyKey> {
    (1..=67).filter_map(ui_ai_lang::PropertyKey::from_raw)
        .find(|key| key.source_name() == name)
        .or_else(|| match name {
            "background" => Some(ui_ai_lang::PropertyKey::Background),
            "backgroundColor" => Some(ui_ai_lang::PropertyKey::Background),
            "color" => Some(ui_ai_lang::PropertyKey::Color),
            "translateX" => Some(ui_ai_lang::PropertyKey::TranslateX),
            "translateY" => Some(ui_ai_lang::PropertyKey::TranslateY),
            "zIndex" => Some(ui_ai_lang::PropertyKey::Z),
            "borderRadius" => Some(ui_ai_lang::PropertyKey::Radius),
            _ => None,
        })
}

fn parse_color(value: &str) -> Option<u32> {
    let value = value.trim();
    let hex = value.strip_prefix('#')?;
    match hex.len() {
        3 => {
            let r = u32::from_str_radix(&hex[0..1], 16).ok()? * 17;
            let g = u32::from_str_radix(&hex[1..2], 16).ok()? * 17;
            let b = u32::from_str_radix(&hex[2..3], 16).ok()? * 17;
            Some((r << 24) | (g << 16) | (b << 8) | 0xff)
        }
        6 => Some((u32::from_str_radix(hex, 16).ok()? << 8) | 0xff),
        8 => u32::from_str_radix(hex, 16).ok(),
        _ => None,
    }
}

fn parse_runtime_property(
    key: ui_ai_lang::PropertyKey,
    value: &str,
) -> Result<ui_ai_lang::PropertyValue, String> {
    use ui_ai_lang::{PropertyKey as K, PropertyValue as V};

    if matches!(key, K::Background | K::Color) {
        return parse_color(value).map(V::Rgba)
            .ok_or_else(|| format!("invalid hex color for {:?}: {value}", key));
    }

    if key == K::Display {
        if !matches!(value, "none" | "block" | "row" | "col" | "flex" | "grid") {
            return Err(format!("invalid display value: {value}"));
        }
        return Ok(V::String(value.to_owned()));
    }

    if matches!(key, K::Direction | K::Pack | K::Align | K::Anchor |
        K::Fit | K::Blend | K::TextAs | K::Role | K::InputKind | K::Action |
        K::OnClick | K::OnHover | K::Name | K::Placeholder | K::Alt |
        K::Border | K::Shadow | K::Clip | K::PathData | K::FormMethod |
        K::FontWeight | K::TextAlign | K::GridColumns | K::GridRows) {
        return Ok(V::String(value.to_owned()));
    }

    if matches!(key, K::Offset | K::View) {
        let trimmed = value.trim().trim_start_matches('[').trim_end_matches(']');
        let pair: Result<Vec<f32>, _> = trimmed.split(',')
            .map(|part| {
                let part = part.trim().strip_suffix("px").unwrap_or(part.trim());
                part.parse::<f32>()
            })
            .collect();
        let pair = pair.map_err(|_| format!("invalid pair property value: {value}"))?;
        if pair.len() != 2 || pair.iter().any(|number| !number.is_finite()) {
            return Err(format!("pair property requires two finite numbers: {value}"));
        }
        return Ok(V::DimPair(pair[0], pair[1]));
    }

    if key == K::Pad {
        let trimmed = value.trim().trim_start_matches('[').trim_end_matches(']');
        if trimmed.contains(',') {
            let pair: Result<Vec<f32>, _> = trimmed.split(',')
                .map(|part| {
                    let part = part.trim().strip_suffix("px").unwrap_or(part.trim());
                    part.parse::<f32>()
                })
                .collect();
            let pair = pair.map_err(|_| format!("invalid padding pair: {value}"))?;
            if pair.len() == 2 && pair.iter().all(|number| number.is_finite()) {
                return Ok(V::DimPair(pair[0], pair[1]));
            }
            return Err(format!("padding pair requires two finite numbers: {value}"));
        }
        return Ok(V::String(value.to_owned()));
    }

    let numeric = value.trim().strip_suffix("px")
        .or_else(|| value.trim().strip_suffix("dp"))
        .or_else(|| value.trim().strip_suffix("dip"))
        .or_else(|| value.trim().strip_suffix("pt"))
        .unwrap_or(value.trim());
    let number = numeric.parse::<f32>()
        .map_err(|_| format!("property {:?} requires a numeric value: {value}", key))?;
    if !number.is_finite() {
        return Err(format!("property {:?} must be finite: {value}", key));
    }
    if key == K::Opacity && !(0.0..=1.0).contains(&number) {
        return Err(format!("opacity must be between 0 and 1: {value}"));
    }
    Ok(V::F32(number))
}

fn runtime_queue_property(
    runtime: &mut UiAiRuntime,
    node_idx: u32,
    property: &str,
    value: &str,
) -> Result<(), String> {
    let key = property_key(property).ok_or_else(|| format!("unsupported UI-AI property: {property}"))?;
    let value = parse_runtime_property(key, value)?;
    runtime.state.queue_set_property(node_idx as usize, key, value).map_err(error_string)
}

fn runtime_toggle_class(
    runtime: &mut UiAiRuntime,
    node_idx: u32,
    class_name: &str,
    force: i8,
) -> Result<(), String> {
    let force = match force { -1 => None, 0 => Some(false), 1 => Some(true), _ => return Err("invalid class toggle force".to_owned()) };
    runtime.state.queue_toggle_class_for_node(node_idx as usize, class_name, force)
        .map_err(error_string)
}

fn runtime_set_text_metrics(
    runtime: &mut UiAiRuntime,
    node_idx: u32,
    width: f32,
    height: f32,
) -> Result<(), String> {
    if !width.is_finite() || !height.is_finite() || width < 0.0 || height < 0.0 {
        return Err("text metrics must be finite and non-negative".to_owned());
    }
    runtime.text_metrics.insert(node_idx as usize, (width, height));
    Ok(())
}

fn runtime_dispatch_pointer(runtime: &mut UiAiRuntime, x: f32, y: f32, kind: &str) -> String {
    let kind = match kind {
        "click" => ui_ai_lang::js_bridge::PointerEventKind::Click,
        "pointermove" => ui_ai_lang::js_bridge::PointerEventKind::Move,
        "pointerenter" => ui_ai_lang::js_bridge::PointerEventKind::Enter,
        "pointerleave" => ui_ai_lang::js_bridge::PointerEventKind::Leave,
        _ => return "null".to_owned(),
    };
    runtime.state.dispatch_pointer_event(x, y, kind)
        .map(|index| index.to_string()).unwrap_or_else(|| "null".to_owned())
}
fn runtime_dispatch_input(runtime: &mut UiAiRuntime, node_idx: u32, value: &str) -> Result<(), String> {
    runtime.state.dispatch_input_event(node_idx as usize, value).map_err(error_string)
}
fn runtime_dispatch_change(runtime: &mut UiAiRuntime, node_idx: u32, value: &str) -> Result<(), String> {
    runtime.state.dispatch_change_event(node_idx as usize, value).map_err(error_string)
}
fn runtime_dispatch_submit(runtime: &mut UiAiRuntime, node_idx: u32) -> Result<(), String> {
    runtime.state.dispatch_submit(node_idx as usize).map_err(error_string)
}

fn runtime_commit_batch(runtime: &mut UiAiRuntime) -> Result<ffi::RuntimeFrameResult, String> {
    let metrics = runtime.text_metrics.clone();
    let commit = runtime.state.commit_microtask_batch(|node_idx, _text| {
        metrics.get(&node_idx).copied()
    }).map_err(error_string)?;
    let scene_updates_json = serialize_scene_updates(&runtime.state, &commit);
    Ok(ffi::RuntimeFrameResult {
        dirty_flag: commit.dirty as u8,
        layout_generation: commit.layout_generation,
        scene_updates_json,
        events_json: runtime.state.drain_events_json(),
    })
}

fn serialize_scene_updates(
    state: &ui_ai_lang::js_bridge::RuntimeState,
    commit: &ui_ai_lang::js_bridge::FrameCommit,
) -> String {
    use ui_ai_lang::js_bridge::RuntimeValue;
    use ui_ai_lang::PropertyValue;

    let signals = commit.changed_signals.iter().filter_map(|index| {
        let slot = state.signals().get(*index as usize)?;
        let value = match slot.value() {
            RuntimeValue::Bool(value) => value.to_string(),
            RuntimeValue::F32(value) => value.to_string(),
            RuntimeValue::String(value) => format!("\"{}\"", escape_json(&value)),
        };
        Some(format!(
            "{{\"index\":{},\"name\":{},\"value\":{}}}",
            index,
            json_option(slot.name.as_deref()),
            value,
        ))
    }).collect::<Vec<_>>().join(",");

    let nodes = commit.changed_nodes.iter().map(|index| {
        let patch = state.dynamic_patches().get(*index);
        let info = state.get_node_info(*index);
        let text = patch.and_then(|patch| patch.text.as_deref());
        let value = patch.and_then(|patch| patch.value.as_deref());
        let classes = patch.map(|patch| patch.classes.iter().map(|(name, enabled)| {
            format!("\"{}\":{}", escape_json(name), enabled)
        }).collect::<Vec<_>>().join(",")).unwrap_or_default();
        let properties = patch.map(|patch| patch.properties.iter().map(|(key, value)| {
            let encoded = match value {
                PropertyValue::F32(value) => value.to_string(),
                PropertyValue::Rgba(value) => format!("\"#{value:08x}\""),
                PropertyValue::DimPair(a, b) => format!("[{a},{b}]"),
                PropertyValue::String(value) => format!("\"{}\"", escape_json(value)),
                PropertyValue::TokenRef(index) => index.to_string(),
            };
            format!("\"{}\":{}", key.source_name(), encoded)
        }).collect::<Vec<_>>().join(",")).unwrap_or_default();
        format!(
            "{{\"nodeIdx\":{},\"id\":{},\"text\":{},\"value\":{},\"classes\":{{{}}},\"properties\":{{{}}}}}",
            index,
            json_option(info.as_ref().and_then(|item| item.id.as_deref())),
            json_option(text),
            json_option(value),
            classes,
            properties,
        )
    }).collect::<Vec<_>>().join(",");

    format!("{{\"dirtyFlag\":{},\"layoutGeneration\":{},\"signals\":[{}],\"nodes\":[{}]}}",
        commit.dirty as u8, commit.layout_generation, signals, nodes)
}

fn runtime_validate_autofill_targets(
    runtime: &UiAiRuntime,
    node_indices: &[u32],
) -> bool {
    runtime.state.validate_autofill_targets(node_indices).is_ok()
}

fn runtime_apply_autofill(
    runtime: &mut UiAiRuntime,
    node_indices: &[u32],
    values_utf8: &str,
    byte_offsets: &[u32],
) -> Result<(), String> {
    if byte_offsets.len() != node_indices.len().saturating_add(1)
        || byte_offsets.first().copied() != Some(0)
        || byte_offsets.last().copied() != Some(values_utf8.len() as u32)
    {
        return Err("Autofill UTF-8 offset table is invalid".to_owned());
    }
    let mut patches = Vec::with_capacity(node_indices.len());
    for (index, node_idx) in node_indices.iter().copied().enumerate() {
        let start = byte_offsets[index] as usize;
        let end = byte_offsets[index + 1] as usize;
        if start > end
            || !values_utf8.is_char_boundary(start)
            || !values_utf8.is_char_boundary(end)
        {
            return Err("Autofill UTF-8 offsets split a scalar value".to_owned());
        }
        patches.push((node_idx, values_utf8[start..end].to_owned()));
    }
    // Queue only after the entire packed buffer and all UTF-8 boundaries have
    // been validated. CommitBeforeFrame performs one atomic runtime batch.
    ui_ai_lang::projections::queue_autofill_values(&mut runtime.state, &patches)
        .map_err(error_string)
}

fn runtime_emit_paint(runtime: &UiAiRuntime) -> Result<ffi::RuntimePaintFrame, String> {
    let stream = runtime.state.emit_paint_stream().map_err(error_string)?;
    let root = runtime.state.layout_result().boxes.first()
        .ok_or_else(|| "UI-AI scene has no root layout box".to_owned())?;
    if !root.width.is_finite() || !root.height.is_finite() ||
        root.width <= 0.0 || root.height <= 0.0 {
        return Err("UI-AI root layout has an empty or invalid extent".to_owned());
    }
    Ok(ffi::RuntimePaintFrame {
        ops: stream.operation_wire_bytes().to_vec(),
        data: stream.data_bytes().to_vec(),
        record_size: 100,
        content_width: root.width,
        content_height: root.height,
        generation: runtime.state.paint_generation(),
    })
}

fn runtime_find_text(
    runtime: &UiAiRuntime,
    query: &str,
    case_sensitive: bool,
) -> Result<String, String> {
    let projection = ui_ai_lang::projections::ProjectionSnapshot::from_runtime(&runtime.state)
        .map_err(error_string)?;
    Ok(projection.find_matches_json(query, case_sensitive))
}

fn runtime_copy_selection(
    runtime: &UiAiRuntime,
    start_x: f32,
    start_y: f32,
    end_x: f32,
    end_y: f32,
) -> String {
    if ![start_x, start_y, end_x, end_y].iter().all(|value| value.is_finite()) {
        return String::new();
    }
    let Ok(projection) =
        ui_ai_lang::projections::ProjectionSnapshot::from_runtime(&runtime.state)
    else {
        return String::new();
    };
    projection
        .copy_selected_text_at((start_x, start_y), (end_x, end_y))
        .unwrap_or_default()
}

fn runtime_selection_paint(
    runtime: &UiAiRuntime,
    start_x: f32,
    start_y: f32,
    end_x: f32,
    end_y: f32,
    color: u32,
) -> Result<ffi::RuntimePaintFrame, String> {
    if ![start_x, start_y, end_x, end_y].iter().all(|value| value.is_finite()) {
        return Err("selection coordinates must be finite".to_owned());
    }
    let projection = ui_ai_lang::projections::ProjectionSnapshot::from_runtime(&runtime.state)
        .map_err(error_string)?;
    let selection = projection.flat_text_index()
        .select_range((start_x, start_y), (end_x, end_y))
        .ok_or_else(|| "selection does not intersect projected text".to_owned())?;
    let stream = projection.flat_text_index()
        .selection_paint_stream(&selection, color)
        .map_err(error_string)?;
    let root = runtime.state.layout_result().boxes.first()
        .ok_or_else(|| "UI-AI scene has no root layout box".to_owned())?;
    Ok(ffi::RuntimePaintFrame {
        ops: stream.operation_wire_bytes().to_vec(),
        data: stream.data_bytes().to_vec(),
        record_size: if stream.ops.is_empty() { 0 } else { 100 },
        content_width: root.width,
        content_height: root.height,
        generation: runtime.state.paint_generation(),
    })
}

fn runtime_translatable_units_json(runtime: &UiAiRuntime) -> Result<String, String> {
    let projection = ui_ai_lang::projections::ProjectionSnapshot::from_runtime(&runtime.state)
        .map_err(error_string)?;
    Ok(projection.extract_translatable_units_json())
}

fn runtime_queue_translations(
    runtime: &mut UiAiRuntime,
    node_indices: &[u32],
    translations_utf8: &str,
    byte_offsets: &[u32],
) -> Result<(), String> {
    if byte_offsets.len() != node_indices.len().saturating_add(1)
        || byte_offsets.first().copied() != Some(0)
        || byte_offsets.last().copied() != Some(translations_utf8.len() as u32)
    {
        return Err("translation UTF-8 offset table is invalid".to_owned());
    }
    let mut patches = Vec::with_capacity(node_indices.len());
    for (index, node_idx) in node_indices.iter().copied().enumerate() {
        let start = byte_offsets[index] as usize;
        let end = byte_offsets[index + 1] as usize;
        if start > end
            || !translations_utf8.is_char_boundary(start)
            || !translations_utf8.is_char_boundary(end)
        {
            return Err("translation UTF-8 offsets split a scalar value".to_owned());
        }
        patches.push((node_idx, translations_utf8[start..end].to_owned()));
    }

    let mut projection =
        ui_ai_lang::projections::ProjectionSnapshot::from_runtime(&runtime.state)
            .map_err(error_string)?;
    projection
        .apply_translations_to_runtime(&mut runtime.state, &patches)
        .map_err(error_string)?;
    Ok(())
}

fn runtime_ax_tree_json(runtime: &UiAiRuntime) -> Result<String, String> {
    let projection = ui_ai_lang::projections::ProjectionSnapshot::from_runtime(&runtime.state)
        .map_err(error_string)?;
    let update = projection.build_ax_tree_update();
    update.validate().map_err(error_string)?;
    Ok(update.to_json())
}

fn runtime_autofill_forms_json(runtime: &UiAiRuntime) -> Result<String, String> {
    let projection = ui_ai_lang::projections::ProjectionSnapshot::from_runtime(&runtime.state)
        .map_err(error_string)?;
    Ok(projection.extract_form_data_json())
}

fn runtime_handle_cdp_command(
    runtime: &mut UiAiRuntime,
    method: &str,
    params_json: &str,
) -> Result<ffi::RuntimeCdpResult, String> {
    let mut projection = ui_ai_lang::projections::ProjectionSnapshot::from_runtime(&runtime.state)
        .map_err(error_string)?;
    let response_json = projection
        .handle_cdp_command(method, params_json)
        .map_err(error_string)?;
    let paint = projection.overlay_paint_stream();
    let ops = paint.operation_wire_bytes().to_vec();
    let data = paint.data_bytes().to_vec();
    Ok(ffi::RuntimeCdpResult {
        response_json,
        ops,
        data,
        record_size: if paint.ops.is_empty() { 0 } else { 100 },
    })
}

fn runtime_paint_generation(runtime: &UiAiRuntime) -> u64 {
    runtime.state.paint_generation()
}

fn runtime_update_viewport(
    runtime: &mut UiAiRuntime,
    width: f32,
    height: f32,
) -> Result<(), String> {
    let next = constraints(width, height)?;
    runtime.state.update_constraints(next).map(|_| ()).map_err(error_string)
}

fn runtime_drain_events(runtime: &mut UiAiRuntime) -> String {
    runtime.state.drain_events_json()
}

fn json_option(value: Option<&str>) -> String {
    value.map(|value| format!("\"{}\"", escape_json(value))).unwrap_or_else(|| "null".to_owned())
}
fn escape_json(value: &str) -> String {
    let mut result = String::new();
    for ch in value.chars() {
        match ch {
            '"' => result.push_str("\\\""),
            '\\' => result.push_str("\\\\"),
            '\n' => result.push_str("\\n"),
            '\r' => result.push_str("\\r"),
            '\t' => result.push_str("\\t"),
            c if c < '\u{20}' => result.push_str(&format!("\\u{:04x}", c as u32)),
            c => result.push(c),
        }
    }
    result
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
