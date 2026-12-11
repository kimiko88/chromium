// Copyright 2026
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#![forbid(unsafe_code)]

//! Flat, reusable paint stream shared by the GPU and PDF backends.
//! Per-op data is inline. Variable-size text/path/image payloads live in one
//! byte arena addressed by offsets; clearing a stream retains both capacities.

use crate::layout::{LayoutBox, LayoutResult};
use crate::sgbin::{PropertyValueView, SceneGraphView};
use crate::{NodeKind, PropertyKey};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u16)]
pub enum PaintOpCode {
    DrawRect = 1,
    DrawRoundedRect = 2,
    DrawLinearGradient = 3,
    DrawDropShadow = 4,
    DrawPath = 5,
    DrawTextRun = 6,
    DrawImage = 7,
    PushLayer = 8,
    PopLayer = 9,
    PushTransform = 10,
    PopTransform = 11,
    PushClip = 12,
    PopClip = 13,
    BackdropBlur = 14,
}

/// Stable C ABI. The record is 100 bytes on supported Chromium targets:
/// u16/u16/u32 + four f32 bounds + sixteen f32 values + u32 color + u32/u32
/// payload range. No Rust enum or pointer crosses the ABI.
#[derive(Clone, Copy, Debug, PartialEq)]
#[repr(C)]
pub struct PaintOp {
    pub opcode: u16,
    pub flags: u16,
    pub resource_id: u32,
    pub bounds: [f32; 4],
    pub values: [f32; 16],
    pub color: u32,
    pub data_offset: u32,
    pub data_len: u32,
}

impl PaintOp {
    fn new(code: PaintOpCode) -> Self {
        Self {
            opcode: code as u16,
            flags: 0,
            resource_id: 0,
            bounds: [0.0; 4],
            values: [0.0; 16],
            color: 0,
            data_offset: 0,
            data_len: 0,
        }
    }

    pub fn code(&self) -> Option<PaintOpCode> {
        Some(match self.opcode {
            1 => PaintOpCode::DrawRect,
            2 => PaintOpCode::DrawRoundedRect,
            3 => PaintOpCode::DrawLinearGradient,
            4 => PaintOpCode::DrawDropShadow,
            5 => PaintOpCode::DrawPath,
            6 => PaintOpCode::DrawTextRun,
            7 => PaintOpCode::DrawImage,
            8 => PaintOpCode::PushLayer,
            9 => PaintOpCode::PopLayer,
            10 => PaintOpCode::PushTransform,
            11 => PaintOpCode::PopTransform,
            12 => PaintOpCode::PushClip,
            13 => PaintOpCode::PopClip,
            14 => PaintOpCode::BackdropBlur,
            _ => return None,
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct PaintStream {
    pub ops: Vec<PaintOp>,
    pub op_bytes: Vec<u8>,
    pub data: Vec<u8>,
}

impl PaintStream {
    pub fn with_capacity(op_capacity: usize, data_capacity: usize) -> Self {
        Self {
            ops: Vec::with_capacity(op_capacity),
            op_bytes: Vec::with_capacity(op_capacity.saturating_mul(100)),
            data: Vec::with_capacity(data_capacity),
        }
    }

    /// Retains allocations for reuse on the next animation frame.
    pub fn clear(&mut self) {
        self.ops.clear();
        self.op_bytes.clear();
        self.data.clear();
    }

    pub fn operation_bytes(&self) -> &[PaintOp] { &self.ops }
    /// Little-endian, fixed-width 100-byte C++ wire records.
    pub fn operation_wire_bytes(&self) -> &[u8] { &self.op_bytes }
    pub fn data_bytes(&self) -> &[u8] { &self.data }

    fn push(&mut self, op: PaintOp) {
        debug_assert_eq!(std::mem::size_of::<PaintOp>(), 100);
        self.op_bytes.extend_from_slice(&op.opcode.to_le_bytes());
        self.op_bytes.extend_from_slice(&op.flags.to_le_bytes());
        self.op_bytes.extend_from_slice(&op.resource_id.to_le_bytes());
        for value in op.bounds { self.op_bytes.extend_from_slice(&value.to_bits().to_le_bytes()); }
        for value in op.values { self.op_bytes.extend_from_slice(&value.to_bits().to_le_bytes()); }
        self.op_bytes.extend_from_slice(&op.color.to_le_bytes());
        self.op_bytes.extend_from_slice(&op.data_offset.to_le_bytes());
        self.op_bytes.extend_from_slice(&op.data_len.to_le_bytes());
        self.ops.push(op);
    }

    fn append_data(&mut self, bytes: &[u8]) -> Result<(u32, u32), PaintError> {
        let offset = u32::try_from(self.data.len()).map_err(|_| PaintError::StreamTooLarge)?;
        let len = u32::try_from(bytes.len()).map_err(|_| PaintError::StreamTooLarge)?;
        self.data.extend_from_slice(bytes);
        Ok((offset, len))
    }

    /// Explicit gradient primitive for native UI-AI gradients and renderer
    /// adapters which resolve CSS gradient stops before emitting.
    /// Emit a solid rectangle for selection or DevTools overlay painting.
    /// This is deliberately separate from scene traversal so tooling can add
    /// transient paint without mutating the document tree.
    pub fn draw_overlay_rect(
        &mut self,
        bounds: [f32; 4],
        color: u32,
    ) -> Result<(), PaintError> {
        validate_finite(&bounds)?;
        if bounds[2] < 0.0 || bounds[3] < 0.0 {
            return Err(PaintError::InvalidGeometry);
        }
        let mut op = PaintOp::new(PaintOpCode::DrawRect);
        op.bounds = bounds;
        op.color = color;
        self.push(op);
        Ok(())
    }

    pub fn draw_linear_gradient(
        &mut self,
        bounds: [f32; 4],
        start: [f32; 2],
        end: [f32; 2],
        start_color: u32,
        end_color: u32,
    ) -> Result<(), PaintError> {
        validate_finite(&bounds)?;
        validate_finite(&start)?;
        validate_finite(&end)?;
        let mut op = PaintOp::new(PaintOpCode::DrawLinearGradient);
        op.bounds = bounds;
        op.values[0] = start[0];
        op.values[1] = start[1];
        op.values[2] = end[0];
        op.values[3] = end[1];
        op.color = start_color;
        op.resource_id = end_color;
        self.push(op);
        Ok(())
    }

    pub fn draw_drop_shadow(
        &mut self,
        bounds: [f32; 4],
        color: u32,
        offset: [f32; 2],
        blur_radius: f32,
        spread: f32,
    ) -> Result<(), PaintError> {
        validate_finite(&bounds)?;
        validate_finite(&offset)?;
        validate_finite(&[blur_radius, spread])?;
        if blur_radius < 0.0 { return Err(PaintError::InvalidGeometry); }
        let mut op = PaintOp::new(PaintOpCode::DrawDropShadow);
        // This convenience primitive is not associated with a scene node.
        // Scene-generated shadows set resource_id to the node index in
        // emit_draw_ops; keep the standalone record's resource id at zero.
        op.bounds = bounds;
        op.color = color;
        op.values[0] = offset[0];
        op.values[1] = offset[1];
        op.values[2] = blur_radius;
        op.values[3] = spread;
        self.push(op);
        Ok(())
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PaintError {
    LayoutNodeCountMismatch,
    InvalidGeometry,
    InvalidTree,
    StreamTooLarge,
    UnbalancedStack,
    UnsupportedPaintFeature(&'static str),
}

#[derive(Clone, Copy, Debug, Default)]
struct AbsoluteBox {
    x: f32,
    y: f32,
    width: f32,
    height: f32,
}

#[derive(Clone, Copy, Debug, Default)]
struct ExitState {
    layer: bool,
    transform: bool,
    clip: bool,
}

enum Work {
    Enter(usize),
    Exit(ExitState),
}

fn validate_finite(values: &[f32]) -> Result<(), PaintError> {
    if values.iter().all(|value| value.is_finite()) {
        Ok(())
    } else {
        Err(PaintError::InvalidGeometry)
    }
}

fn signal_value(
    view: &SceneGraphView<'_>,
    index: u32,
    signal_overrides: &[(u32, f32)],
) -> Option<f32> {
    let signal = view.signals().get(index as usize)?;
    Some(signal_overrides.iter().rev()
        .find(|(candidate, _)| *candidate == index)
        .map(|(_, value)| *value)
        .unwrap_or(signal.current_value))
}

fn property_with_signals<'a>(
    view: &SceneGraphView<'a>,
    node_index: usize,
    key: PropertyKey,
    signal_overrides: &[(u32, f32)],
) -> Option<PropertyValueView<'a>> {
    let node = view.node(node_index)?;
    let prop = view.properties_for(node).iter().rev().find(|prop| prop.key == key)?;
    let mut value = prop.value.clone();
    for _ in 0..8 {
        match value {
            PropertyValueView::TokenRef(index) => value = view.resolve_theme_token(index)?,
            PropertyValueView::SignalRef(index) => {
                let signal = view.signals().get(index as usize)?;
                value = match signal.kind {
                    1 | 2 => PropertyValueView::F32(
                        signal_value(view, index, signal_overrides)?,
                    ),
                    _ => return None,
                };
            }
            PropertyValueView::Conditional { signal, value: inner } => {
                if signal_value(view, signal, signal_overrides)? == 0.0 {
                    return None;
                }
                value = *inner;
            }
            _ => return Some(value),
        }
    }
    None
}

fn property<'a>(
    view: &SceneGraphView<'a>,
    node_index: usize,
    key: PropertyKey,
) -> Option<PropertyValueView<'a>> {
    property_with_signals(view, node_index, key, &[])
}

fn number_with_signals(
    view: &SceneGraphView<'_>,
    index: usize,
    key: PropertyKey,
    signal_overrides: &[(u32, f32)],
) -> Option<f32> {
    match property_with_signals(view, index, key, signal_overrides)? {
        PropertyValueView::F32(value) => Some(value),
        _ => None,
    }
}
fn number(view: &SceneGraphView<'_>, index: usize, key: PropertyKey) -> Option<f32> {
    number_with_signals(view, index, key, &[])
}
fn color_with_signals(
    view: &SceneGraphView<'_>,
    index: usize,
    key: PropertyKey,
    signal_overrides: &[(u32, f32)],
) -> Option<u32> {
    match property_with_signals(view, index, key, signal_overrides)? {
        PropertyValueView::Rgba(value) => Some(value),
        _ => None,
    }
}
fn color(view: &SceneGraphView<'_>, index: usize, key: PropertyKey) -> Option<u32> {
    color_with_signals(view, index, key, &[])
}
fn string_with_signals<'data>(
    view: &SceneGraphView<'data>,
    index: usize,
    key: PropertyKey,
    signal_overrides: &[(u32, f32)],
) -> Option<&'data str> {
    match property_with_signals(view, index, key, signal_overrides)? {
        PropertyValueView::StringRef(value) => Some(value),
        _ => None,
    }
}
fn string<'data>(view: &SceneGraphView<'data>, index: usize, key: PropertyKey) -> Option<&'data str> {
    string_with_signals(view, index, key, &[])
}

fn has_property(
    view: &SceneGraphView<'_>,
    index: usize,
    key: PropertyKey,
) -> bool {
    view.node(index).is_some_and(|node|
        view.properties_for(node).iter().any(|property| property.key == key))
}

fn text_numeric_property(
    view: &SceneGraphView<'_>,
    index: usize,
    key: PropertyKey,
    signal_overrides: &[(u32, f32)],
    default: f32,
) -> f32 {
    if !has_property(view, index, key) {
        return default;
    }
    match property_with_signals(view, index, key, signal_overrides) {
        Some(PropertyValueView::F32(value)) => value,
        _ => -1.0, // Explicitly mark a style which the current paint ABI cannot represent.
    }
}

fn text_align_flags(
    view: &SceneGraphView<'_>,
    index: usize,
    signal_overrides: &[(u32, f32)],
) -> u16 {
    if !has_property(view, index, PropertyKey::TextAlign) {
        return 0; // Default: start.
    }
    match property_with_signals(view, index, PropertyKey::TextAlign, signal_overrides) {
        Some(PropertyValueView::StringRef("start" | "left")) => 0,
        Some(PropertyValueView::StringRef("center")) => 1,
        Some(PropertyValueView::StringRef("end" | "right")) => 2,
        Some(PropertyValueView::StringRef("justify")) => 3,
        _ => u16::MAX,
    }
}

fn validate_paint_support(
    view: &SceneGraphView<'_>,
    index: usize,
    signal_overrides: &[(u32, f32)],
) -> Result<(), PaintError> {
    let node = view.node(index).ok_or(PaintError::InvalidTree)?;
    match node.kind {
        NodeKind::Input => {
            return Err(PaintError::UnsupportedPaintFeature(
                "input controls require native control painting",
            ));
        }
        NodeKind::Button | NodeKind::Link | NodeKind::Interact => {
            return Err(PaintError::UnsupportedPaintFeature(
                "interactive nodes require compositor hit-test and event dispatch",
            ));
        }
        NodeKind::Image => {
            return Err(PaintError::UnsupportedPaintFeature(
                "image resources require a Blink image resolver",
            ));
        }
        _ => {}
    }

    if has_property(view, index, PropertyKey::Border) {
        return Err(PaintError::UnsupportedPaintFeature(
            "border painting is not represented in PaintOp v1",
        ));
    }
    if has_property(view, index, PropertyKey::Shadow) {
        return Err(PaintError::UnsupportedPaintFeature(
            "CSS shadow parsing is not represented in PaintOp v1",
        ));
    }
    if has_property(view, index, PropertyKey::Disabled) {
        return Err(PaintError::UnsupportedPaintFeature(
            "disabled control appearance is not represented in PaintOp v1",
        ));
    }
    if has_property(view, index, PropertyKey::Action) ||
        has_property(view, index, PropertyKey::OnClick) ||
        has_property(view, index, PropertyKey::OnHover) {
        return Err(PaintError::UnsupportedPaintFeature(
            "event handlers require compositor hit-test and event dispatch",
        ));
    }
    if has_property(view, index, PropertyKey::Blend) &&
        !matches!(
            property_with_signals(view, index, PropertyKey::Blend, signal_overrides),
            Some(PropertyValueView::StringRef("normal"))
        ) {
        return Err(PaintError::UnsupportedPaintFeature(
            "non-normal blend modes require a compositor effect node",
        ));
    }
    if let Some(value) =
        property_with_signals(view, index, PropertyKey::Z, signal_overrides) {
        if !matches!(value, PropertyValueView::F32(value) if value == 0.0) {
            return Err(PaintError::UnsupportedPaintFeature(
                "non-zero z-order requires sibling layer sorting",
            ));
        }
    }
    if has_property(view, index, PropertyKey::BackdropBlur) {
        if !matches!(
            property_with_signals(view, index, PropertyKey::BackdropBlur, signal_overrides),
            Some(PropertyValueView::F32(value)) if value == 0.0
        ) {
            return Err(PaintError::UnsupportedPaintFeature(
                "backdrop blur requires a compositor render surface",
            ));
        }
    }
    Ok(())
}

fn absolute_boxes(
    view: &SceneGraphView<'_>,
    layout: &LayoutResult,
) -> Result<Vec<AbsoluteBox>, PaintError> {
    if layout.boxes.len() != view.nodes().len() {
        return Err(PaintError::LayoutNodeCountMismatch);
    }
    let count = view.nodes().len();
    let mut result = vec![AbsoluteBox::default(); count];
    let mut parent = vec![None; count];
    for (index, node) in view.nodes().iter().enumerate() {
        for child in &node.children {
            if *child >= count || *child <= index || parent[*child].is_some() {
                return Err(PaintError::InvalidTree);
            }
            parent[*child] = Some(index);
        }
    }
    for index in 0..count {
        let local = layout.boxes[index];
        let (parent_x, parent_y) = parent[index]
            .map(|parent_index| (result[parent_index].x, result[parent_index].y))
            .unwrap_or((0.0, 0.0));
        result[index] = AbsoluteBox {
            x: parent_x + local.x,
            y: parent_y + local.y,
            width: local.width,
            height: local.height,
        };
        validate_finite(&[
            result[index].x, result[index].y,
            result[index].width, result[index].height,
        ])?;
    }
    Ok(result)
}

fn emit_payload(
    stream: &mut PaintStream,
    code: PaintOpCode,
    node_index: usize,
    bounds: AbsoluteBox,
    color: u32,
    payload: &str,
    font_size: f32,
    font_weight: f32,
    text_align: u16,
    max_lines: f32,
) -> Result<(), PaintError> {
    let (offset, len) = stream.append_data(payload.as_bytes())?;
    let mut op = PaintOp::new(code);
    op.resource_id = u32::try_from(node_index).map_err(|_| PaintError::StreamTooLarge)?;
    op.bounds = [bounds.x, bounds.y, bounds.width, bounds.height];
    op.color = color;
    op.data_offset = offset;
    op.data_len = len;
    op.values[0] = font_size;
    op.values[1] = font_weight;
    op.values[2] = max_lines;
    op.flags = text_align;
    stream.push(op);
    Ok(())
}

fn identity_matrix() -> [f32; 16] {
    [
        1.0, 0.0, 0.0, 0.0,
        0.0, 1.0, 0.0, 0.0,
        0.0, 0.0, 1.0, 0.0,
        0.0, 0.0, 0.0, 1.0,
    ]
}

fn emit_transform(
    stream: &mut PaintStream,
    view: &SceneGraphView<'_>,
    index: usize,
    signal_overrides: &[(u32, f32)],
) -> Result<bool, PaintError> {
    let tx = number_with_signals(view, index, PropertyKey::TranslateX, signal_overrides).unwrap_or(0.0);
    let ty = number_with_signals(view, index, PropertyKey::TranslateY, signal_overrides).unwrap_or(0.0);
    let rotation = number_with_signals(view, index, PropertyKey::Rotate, signal_overrides).unwrap_or(0.0).to_radians();
    let scale = number_with_signals(view, index, PropertyKey::Scale, signal_overrides).unwrap_or(1.0);
    validate_finite(&[tx, ty, rotation, scale])?;
    if tx == 0.0 && ty == 0.0 && rotation == 0.0 && scale == 1.0 {
        return Ok(false);
    }
    let cosine = rotation.cos() * scale;
    let sine = rotation.sin() * scale;
    let mut matrix = identity_matrix();
    matrix[0] = cosine;
    matrix[1] = sine;
    matrix[4] = -sine;
    matrix[5] = cosine;
    matrix[12] = tx;
    matrix[13] = ty;
    let mut op = PaintOp::new(PaintOpCode::PushTransform);
    op.resource_id = u32::try_from(index).map_err(|_| PaintError::StreamTooLarge)?;
    op.values = matrix;
    stream.push(op);
    Ok(true)
}

fn emit_draw_ops(
    stream: &mut PaintStream,
    view: &SceneGraphView<'_>,
    index: usize,
    bounds: AbsoluteBox,
    signal_overrides: &[(u32, f32)],
) -> Result<(), PaintError> {
    let background = color_with_signals(view, index, PropertyKey::Background, signal_overrides);
    let foreground = color_with_signals(view, index, PropertyKey::Color, signal_overrides).unwrap_or(0x000000ff);
    let radius = number_with_signals(view, index, PropertyKey::Radius, signal_overrides).unwrap_or(0.0).max(0.0);
    if let Some(background) = background {
        let mut op = PaintOp::new(if radius > 0.0 {
            PaintOpCode::DrawRoundedRect
        } else {
            PaintOpCode::DrawRect
        });
        op.resource_id = u32::try_from(index).map_err(|_| PaintError::StreamTooLarge)?;
        op.bounds = [bounds.x, bounds.y, bounds.width, bounds.height];
        op.color = background;
        op.values[0] = radius;
        stream.push(op);
    }

    let node = view.node(index).ok_or(PaintError::InvalidTree)?;
    match node.kind {
        NodeKind::Text | NodeKind::Rich | NodeKind::Prose | NodeKind::Button | NodeKind::Link => {
            if let Some(text) = node.payload {
                let font_size = text_numeric_property(
                    view, index, PropertyKey::FontSize, signal_overrides, 16.0,
                );
                let font_weight = text_numeric_property(
                    view, index, PropertyKey::FontWeight, signal_overrides, 400.0,
                );
                let max_lines = text_numeric_property(
                    view, index, PropertyKey::Lines, signal_overrides, 0.0,
                );
                emit_payload(
                    stream, PaintOpCode::DrawTextRun, index, bounds, foreground, text,
                    font_size, font_weight,
                    text_align_flags(view, index, signal_overrides), max_lines,
                )?;
            }
        }
        NodeKind::Image => {
            if let Some(source) = node.payload {
                emit_payload(stream, PaintOpCode::DrawImage, index, bounds, 0, source, 0.0, 0.0, 0, 0.0)?;
            }
        }
        NodeKind::Path => {
            let path_data = node.payload.or_else(|| string(view, index, PropertyKey::PathData));
            if let Some(path_data) = path_data {
                emit_payload(stream, PaintOpCode::DrawPath, index, bounds, foreground, path_data, 0.0, 0.0, 0, 0.0)?;
            }
        }
        _ => {}
    }

    if let Some(shadow) = string_with_signals(view, index, PropertyKey::Shadow, signal_overrides) {
        let (offset, len) = stream.append_data(shadow.as_bytes())?;
        let mut op = PaintOp::new(PaintOpCode::DrawDropShadow);
        op.resource_id = u32::try_from(index).map_err(|_| PaintError::StreamTooLarge)?;
        op.bounds = [bounds.x, bounds.y, bounds.width, bounds.height];
        op.color = 0x00000066;
        op.data_offset = offset;
        op.data_len = len;
        op.values[2] = 8.0;
        stream.push(op);
    }
    if let Some(radius) = number_with_signals(view, index, PropertyKey::BackdropBlur, signal_overrides) {
        if radius > 0.0 {
            let mut op = PaintOp::new(PaintOpCode::BackdropBlur);
            op.resource_id = u32::try_from(index).map_err(|_| PaintError::StreamTooLarge)?;
            op.bounds = [bounds.x, bounds.y, bounds.width, bounds.height];
            op.values[0] = radius;
            stream.push(op);
        }
    }
    Ok(())
}

fn emit_scene(
    view: &SceneGraphView<'_>,
    layout: &LayoutResult,
    stream: &mut PaintStream,
    signal_overrides: &[(u32, f32)],
) -> Result<(), PaintError> {
    stream.clear();
    let boxes = absolute_boxes(view, layout)?;
    let mut work = vec![Work::Enter(0)];
    let mut depth = 0usize;

    while let Some(item) = work.pop() {
        match item {
            Work::Enter(index) => {
                let node = view.node(index).ok_or(PaintError::InvalidTree)?;
                validate_paint_support(view, index, signal_overrides)?;
                let bounds = boxes[index];

                let opacity = number_with_signals(view, index, PropertyKey::Opacity, signal_overrides).unwrap_or(1.0);
                let z = number_with_signals(view, index, PropertyKey::Z, signal_overrides).unwrap_or(0.0);
                validate_finite(&[opacity, z])?;
                let layer = node.kind == NodeKind::Layer || opacity < 1.0 || z != 0.0;
                if layer {
                    let mut op = PaintOp::new(PaintOpCode::PushLayer);
                    op.resource_id = u32::try_from(index).map_err(|_| PaintError::StreamTooLarge)?;
                    op.bounds = [bounds.x, bounds.y, bounds.width, bounds.height];
                    op.values[0] = z;
                    op.values[1] = opacity.clamp(0.0, 1.0);
                    stream.push(op);
                    depth += 1;
                }

                let mut transform = emit_transform(stream, view, index, signal_overrides)?;
                if node.kind == NodeKind::Transform && !transform {
                    let mut op = PaintOp::new(PaintOpCode::PushTransform);
                    op.resource_id = u32::try_from(index).map_err(|_| PaintError::StreamTooLarge)?;
                    op.values = identity_matrix();
                    stream.push(op);
                    transform = true;
                }
                if transform { depth += 1; }

                let clip = node.kind == NodeKind::Clip;
                if clip {
                    let mut op = PaintOp::new(PaintOpCode::PushClip);
                    op.resource_id = u32::try_from(index).map_err(|_| PaintError::StreamTooLarge)?;
                    op.bounds = [bounds.x, bounds.y, bounds.width, bounds.height];
                    op.values[0] = number_with_signals(view, index, PropertyKey::Radius, signal_overrides).unwrap_or(0.0);
                    stream.push(op);
                    depth += 1;
                }

                emit_draw_ops(stream, view, index, bounds, signal_overrides)?;
                work.push(Work::Exit(ExitState { layer, transform, clip }));
                for child in node.children.iter().rev() {
                    work.push(Work::Enter(*child));
                }
            }
            Work::Exit(exit) => {
                if exit.clip {
                    stream.push(PaintOp::new(PaintOpCode::PopClip));
                    depth -= 1;
                }
                if exit.transform {
                    stream.push(PaintOp::new(PaintOpCode::PopTransform));
                    depth -= 1;
                }
                if exit.layer {
                    stream.push(PaintOp::new(PaintOpCode::PopLayer));
                    depth -= 1;
                }
            }
        }
    }
    if depth != 0 { return Err(PaintError::UnbalancedStack); }
    Ok(())
}

pub fn emit_paint_ops(
    view: &SceneGraphView<'_>,
    layout: &LayoutResult,
    reusable_stream: &mut PaintStream,
) -> Result<(), PaintError> {
    emit_paint_ops_with_signals(view, layout, reusable_stream, &[])
}

/// Emits a new compositor property stream using the previously computed
/// LayoutResult. No constraints pass or layout traversal is invoked here.
pub fn emit_paint_ops_with_signals(
    view: &SceneGraphView<'_>,
    layout: &LayoutResult,
    reusable_stream: &mut PaintStream,
    signal_overrides: &[(u32, f32)],
) -> Result<(), PaintError> {
    for (_, value) in signal_overrides {
        validate_finite(&[*value])?;
    }
    emit_scene(view, layout, reusable_stream, signal_overrides)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::{compute_layout, Constraints};
    use crate::sgbin_writer::write_sgbin;
    use crate::{Property, PropertyValue, ResolvedDocument, SceneNode};

    fn sample_scene() -> Vec<u8> {
        let mut root = SceneNode::new(NodeKind::Layer);
        root.set_property(Property::literal(PropertyKey::Width, PropertyValue::F32(120.0)));
        root.set_property(Property::literal(PropertyKey::Height, PropertyValue::F32(80.0)));
        root.set_property(Property::literal(PropertyKey::Opacity, PropertyValue::F32(0.75)));
        let mut card = SceneNode::new(NodeKind::Box);
        card.set_property(Property::literal(PropertyKey::Width, PropertyValue::F32(100.0)));
        card.set_property(Property::literal(PropertyKey::Height, PropertyValue::F32(60.0)));
        card.set_property(Property::literal(PropertyKey::Background, PropertyValue::Rgba(0x336699ff)));
        card.set_property(Property::literal(PropertyKey::Radius, PropertyValue::F32(8.0)));
        let mut text = SceneNode::new(NodeKind::Text).with_payload("UI-AI");
        text.set_property(Property::literal(PropertyKey::FontSize, PropertyValue::F32(14.0)));
        text.children.clear();
        card.children.push(text);
        root.children.push(card);
        write_sgbin(&ResolvedDocument::new(root)).expect("write")
    }

    #[test]
    fn paint_ops_are_deterministic_and_push_pop_balanced() {
        let bytes = sample_scene();
        let view = SceneGraphView::parse_zero_copy(&bytes).expect("parse");
        let layout = compute_layout(&view, Constraints::default()).expect("layout");
        let mut first = PaintStream::with_capacity(64, 128);
        let mut second = PaintStream::with_capacity(64, 128);
        emit_paint_ops(&view, &layout, &mut first).expect("emit");
        emit_paint_ops(&view, &layout, &mut second).expect("emit again");
        assert_eq!(first, second);

        let mut layers = 0i32;
        let mut transforms = 0i32;
        let mut clips = 0i32;
        for op in &first.ops {
            match op.code().expect("valid opcode") {
                PaintOpCode::PushLayer => layers += 1,
                PaintOpCode::PopLayer => layers -= 1,
                PaintOpCode::PushTransform => transforms += 1,
                PaintOpCode::PopTransform => transforms -= 1,
                PaintOpCode::PushClip => clips += 1,
                PaintOpCode::PopClip => clips -= 1,
                _ => {}
            }
            assert!(layers >= 0 && transforms >= 0 && clips >= 0);
        }
        assert_eq!((layers, transforms, clips), (0, 0, 0));
        assert!(first.ops.iter().any(|op| op.code() == Some(PaintOpCode::DrawRoundedRect)
            && op.color == 0x336699ff));
        assert!(first.ops.iter().any(|op| op.code() == Some(PaintOpCode::DrawTextRun)));
    }

    #[test]
    fn compositor_signal_updates_reuse_layout_and_change_only_layer_ops() {
        use crate::{EasingFunction, Signal, SignalKind};
        let mut root = SceneNode::new(NodeKind::Layer);
        root.set_property(Property::literal(PropertyKey::Width, PropertyValue::F32(100.0)));
        root.set_property(Property::literal(PropertyKey::Height, PropertyValue::F32(60.0)));
        root.props.push(Property {
            key: PropertyKey::Opacity,
            value: PropertyValue::F32(1.0),
            binding: crate::BindingMode::Signal(0),
        });
        root.props.push(Property {
            key: PropertyKey::TranslateX,
            value: PropertyValue::F32(0.0),
            binding: crate::BindingMode::Signal(1),
        });
        let document = ResolvedDocument {
            root,
            theme: Vec::new(),
            signals: vec![
                Signal {
                    kind: SignalKind::F32,
                    easing: EasingFunction::Linear,
                    source_signal: 0,
                    params: [0.0; 3],
                    current_value: 1.0,
                    string_value: None,
                },
                Signal {
                    kind: SignalKind::F32,
                    easing: EasingFunction::Spring,
                    source_signal: 1,
                    params: [180.0, 20.0, 0.0],
                    current_value: 0.0,
                    string_value: None,
                },
            ],
        };
        let bytes = write_sgbin(&document).expect("write");
        let view = SceneGraphView::parse_zero_copy(&bytes).expect("parse");
        let constraints = Constraints::default();
        let layout = compute_layout(&view, constraints).expect("initial layout");
        let original_boxes = layout.boxes.clone();

        let mut stream = PaintStream::with_capacity(16, 0);
        emit_paint_ops_with_signals(&view, &layout, &mut stream, &[
            (0, 0.25),
            (1, 32.0),
        ]).expect("compositor-only emit");

        let layer = stream.ops.iter().find(|op|
            op.code() == Some(PaintOpCode::PushLayer)).expect("layer op");
        let transform = stream.ops.iter().find(|op|
            op.code() == Some(PaintOpCode::PushTransform)).expect("transform op");
        assert_eq!(layer.values[1], 0.25);
        assert_eq!(transform.values[12], 32.0);
        assert_eq!(layout.boxes, original_boxes);
    }

    #[test]
    fn text_style_weight_alignment_and_line_limit_are_serialized() {
        let mut text = SceneNode::new(NodeKind::Text).with_payload("styled text");
        text.set_property(Property::literal(PropertyKey::Width, PropertyValue::F32(160.0)));
        text.set_property(Property::literal(PropertyKey::Height, PropertyValue::F32(48.0)));
        text.set_property(Property::literal(PropertyKey::FontSize, PropertyValue::F32(20.0)));
        text.set_property(Property::literal(PropertyKey::FontWeight, PropertyValue::F32(700.0)));
        text.set_property(Property::literal(
            PropertyKey::TextAlign, PropertyValue::String("center".into()),
        ));
        text.set_property(Property::literal(PropertyKey::Lines, PropertyValue::F32(2.0)));

        let bytes = write_sgbin(&ResolvedDocument::new(text)).expect("write");
        let view = SceneGraphView::parse_zero_copy(&bytes).expect("parse");
        let layout = compute_layout(&view, Constraints::default()).expect("layout");
        let mut stream = PaintStream::default();
        emit_paint_ops(&view, &layout, &mut stream).expect("emit");

        let text_op = stream.ops.iter()
            .find(|op| op.code() == Some(PaintOpCode::DrawTextRun))
            .expect("text paint op");
        assert_eq!(text_op.flags, 1); // center
        assert_eq!(text_op.values[0], 20.0);
        assert_eq!(text_op.values[1], 700.0);
        assert_eq!(text_op.values[2], 2.0);
    }

    #[test]
    fn rejects_interactive_nodes_until_hit_testing_is_connected() {
        let mut button = SceneNode::new(NodeKind::Button).with_payload("Save");
        button.set_property(Property::literal(
            PropertyKey::Width, PropertyValue::F32(80.0),
        ));
        button.set_property(Property::literal(
            PropertyKey::Height, PropertyValue::F32(32.0),
        ));
        let bytes = write_sgbin(&ResolvedDocument::new(button)).expect("write");
        let view = SceneGraphView::parse_zero_copy(&bytes).expect("parse");
        let layout = compute_layout(&view, Constraints::default()).expect("layout");
        let mut stream = PaintStream::default();
        assert!(matches!(
            emit_paint_ops(&view, &layout, &mut stream),
            Err(PaintError::UnsupportedPaintFeature(_))
        ));
    }

    #[test]
    fn rejects_controls_and_images_without_complete_native_paint_support() {
        for kind in [NodeKind::Input, NodeKind::Image] {
            let bytes = write_sgbin(&ResolvedDocument::new(SceneNode::new(kind)))
                .expect("write scene");
            let view = SceneGraphView::parse_zero_copy(&bytes).expect("parse");
            let layout = compute_layout(&view, Constraints::default()).expect("layout");
            let mut stream = PaintStream::default();
            assert!(matches!(
                emit_paint_ops(&view, &layout, &mut stream),
                Err(PaintError::UnsupportedPaintFeature(_))
            ));
        }
    }

    #[test]
    fn rejects_border_styles_not_yet_emitted_to_paint_ops() {
        let mut root = SceneNode::new(NodeKind::Box);
        root.set_property(Property::literal(PropertyKey::Width, PropertyValue::F32(100.0)));
        root.set_property(Property::literal(PropertyKey::Height, PropertyValue::F32(60.0)));
        root.set_property(Property::literal(
            PropertyKey::Border, PropertyValue::String("1px solid #000000".into()),
        ));
        let bytes = write_sgbin(&ResolvedDocument::new(root)).expect("write");
        let view = SceneGraphView::parse_zero_copy(&bytes).expect("parse");
        let layout = compute_layout(&view, Constraints::default()).expect("layout");
        let mut stream = PaintStream::default();
        assert!(matches!(
            emit_paint_ops(&view, &layout, &mut stream),
            Err(PaintError::UnsupportedPaintFeature(_))
        ));
    }

    #[test]
    fn rejects_non_zero_z_order_until_sibling_sorting_exists() {
        let mut root = SceneNode::new(NodeKind::Layer);
        root.set_property(Property::literal(PropertyKey::Width, PropertyValue::F32(100.0)));
        root.set_property(Property::literal(PropertyKey::Height, PropertyValue::F32(60.0)));
        root.set_property(Property::literal(PropertyKey::Z, PropertyValue::F32(1.0)));
        let bytes = write_sgbin(&ResolvedDocument::new(root)).expect("write");
        let view = SceneGraphView::parse_zero_copy(&bytes).expect("parse");
        let layout = compute_layout(&view, Constraints::default()).expect("layout");
        let mut stream = PaintStream::default();
        assert!(matches!(
            emit_paint_ops(&view, &layout, &mut stream),
            Err(PaintError::UnsupportedPaintFeature(_))
        ));
    }

    #[test]
    fn standalone_drop_shadow_is_valid_without_a_scene_node_index() {
        let mut stream = PaintStream::with_capacity(1, 0);
        stream.draw_drop_shadow(
            [1.0, 2.0, 20.0, 12.0],
            0x80402010,
            [3.0, 4.0],
            5.0,
            1.0,
        ).expect("shadow");
        let op = stream.ops.first().expect("emitted shadow");
        assert_eq!(op.code(), Some(PaintOpCode::DrawDropShadow));
        assert_eq!(op.resource_id, 0);
        assert_eq!(op.bounds, [1.0, 2.0, 20.0, 12.0]);
        assert_eq!(op.values[0..4], [3.0, 4.0, 5.0, 1.0]);
    }

    #[test]
    fn paint_stream_reuses_allocations_after_clear() {
        let mut stream = PaintStream::with_capacity(8, 64);
        stream.draw_drop_shadow([0.0, 0.0, 20.0, 20.0], 0x000000ff, [1.0, 2.0], 4.0, 0.0)
            .expect("shadow");
        let ops_ptr = stream.ops.as_ptr();
        let wire_ptr = stream.op_bytes.as_ptr();
        let data_ptr = stream.data.as_ptr();
        stream.clear();
        stream.draw_linear_gradient([0.0, 0.0, 10.0, 10.0], [0.0, 0.0], [10.0, 10.0],
            0x000000ff, 0xffffffff).expect("gradient");
        assert_eq!(stream.ops.as_ptr(), ops_ptr);
        assert_eq!(stream.op_bytes.as_ptr(), wire_ptr);
        assert_eq!(stream.data.as_ptr(), data_ptr);
    }

    #[test]
    fn payload_offsets_are_inside_the_shared_data_arena() {
        let bytes = sample_scene();
        let view = SceneGraphView::parse_zero_copy(&bytes).expect("parse");
        let layout = compute_layout(&view, Constraints::default()).expect("layout");
        let mut stream = PaintStream::default();
        emit_paint_ops(&view, &layout, &mut stream).expect("emit");
        assert_eq!(stream.op_bytes.len(), stream.ops.len() * 100);
        for op in stream.ops.iter().filter(|op| op.data_len > 0) {
            let end = (op.data_offset as usize) + (op.data_len as usize);
            assert!(end <= stream.data.len());
        }
    }
}
