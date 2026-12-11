// Copyright 2026
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#![forbid(unsafe_code)]

//! Deterministic constraint-down / size-up layout.
//!
//! The first traversal pushes available constraints from parent to child. The
//! second traversal measures in reverse preorder and assigns child-local
//! positions. Text and replaced elements use intrinsic measurements exported
//! by Blink; this module never guesses glyph metrics.

use crate::sgbin::{PropertyValueView, SceneGraphView};
use crate::{NodeKind, PropertyKey, PropertyValue};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Constraints {
    pub min_w: f32,
    pub max_w: f32,
    pub min_h: f32,
    pub max_h: f32,
}
impl Constraints {
    pub fn new(min_w: f32, max_w: f32, min_h: f32, max_h: f32) -> Result<Self, LayoutError> {
        let values = [min_w, max_w, min_h, max_h];
        if values.iter().any(|value| !value.is_finite() || *value < 0.0) ||
            min_w > max_w || min_h > max_h {
            return Err(LayoutError::InvalidConstraints);
        }
        Ok(Self { min_w, max_w, min_h, max_h })
    }
}
impl Default for Constraints {
    fn default() -> Self {
        Self { min_w: 0.0, max_w: 16_777_216.0, min_h: 0.0, max_h: 16_777_216.0 }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LayoutBox {
    pub node_index: usize,
    /// Position relative to the parent content box.
    pub x: f32,
    /// Position relative to the parent content box.
    pub y: f32,
    pub width: f32,
    pub height: f32,
}
#[derive(Clone, Debug, PartialEq)]
pub struct LayoutResult { pub boxes: Vec<LayoutBox> }

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LayoutError {
    InvalidConstraints,
    InvalidTree,
    InvalidProperty,
    InvalidSignalKind,
    UnsupportedGrow,
    UnsupportedGridTracks,
    UnsupportedLengthUnit,
    NonFiniteMeasurement,
}

#[derive(Clone, Debug)]
pub(crate) enum LayoutValue<'a> {
    Number(f32),
    Pair(f32, f32),
    Text(&'a str),
    OwnedText(String),
}
#[derive(Clone, Debug)]
pub(crate) struct LayoutProperty<'a> {
    pub key: PropertyKey,
    pub value: LayoutValue<'a>,
}
#[derive(Clone, Debug)]
pub(crate) struct LayoutNode<'a> {
    pub kind: NodeKind,
    pub props: Vec<LayoutProperty<'a>>,
    pub children: Vec<usize>,
}

fn read_property<'node, 'data>(
    node: &'node LayoutNode<'data>,
    key: PropertyKey,
) -> Option<&'node LayoutValue<'data>> {
    node.props.iter().rev().find(|prop| prop.key == key).map(|prop| &prop.value)
}
fn parse_length_text(value: &str) -> Option<f32> {
    let value = value.trim();
    let raw = value.strip_suffix("px").or_else(|| value.strip_suffix("dp"))
        .or_else(|| value.strip_suffix("dip")).or_else(|| value.strip_suffix("pt"))?;
    let parsed = raw.trim().parse::<f32>().ok()?;
    parsed.is_finite().then_some(parsed)
}
fn number<'a>(node: &LayoutNode<'a>, key: PropertyKey) -> Option<f32> {
    match read_property(node, key)? {
        LayoutValue::Number(value) => Some(*value),
        LayoutValue::Pair(first, _second) if key == PropertyKey::IntrinsicWidth || key == PropertyKey::Width => Some(*first),
        LayoutValue::Pair(_first, second) if key == PropertyKey::IntrinsicHeight || key == PropertyKey::Height => Some(*second),
        LayoutValue::Text(value) => parse_length_text(value),
        LayoutValue::OwnedText(value) => parse_length_text(value),
        _ => None,
    }
}
fn text<'node, 'data>(
    node: &'node LayoutNode<'data>,
    key: PropertyKey,
) -> Option<&'node str> {
    match read_property(node, key)? {
        LayoutValue::Text(value) => Some(*value),
        LayoutValue::OwnedText(value) => Some(value.as_str()),
        _ => None,
    }
}
fn clamp(value: f32, min: f32, max: f32) -> f32 { value.max(min).min(max) }
fn gap(node: &LayoutNode<'_>, row_axis: bool) -> f32 {
    let value = if row_axis {
        number(node, PropertyKey::ColumnGap).or_else(|| number(node, PropertyKey::Gap))
    } else {
        number(node, PropertyKey::RowGap).or_else(|| number(node, PropertyKey::Gap))
    };
    value.unwrap_or(0.0).max(0.0)
}
fn equal_fraction_tracks(node: &LayoutNode<'_>, key: PropertyKey) -> bool {
    if number(node, key).is_some() { return true; }
    let Some(raw) = text(node, key) else { return true; };
    let value = raw.trim();
    if let Some(inner) = value.strip_prefix("repeat(").and_then(|v| v.strip_suffix(')')) {
        let mut parts = inner.splitn(2, ',');
        let count = parts.next().unwrap_or("").trim().parse::<usize>().ok();
        let track = parts.next().unwrap_or("").trim();
        return count.is_some_and(|count| count > 0) &&
            (track == "1fr" || track == "minmax(0px, 1fr)" || track == "minmax(0, 1fr)");
    }
    let tracks: Vec<&str> = value.split_whitespace().collect();
    !tracks.is_empty() && tracks.iter().all(|track| *track == "1fr")
}

fn grid_column_count(node: &LayoutNode<'_>, child_count: usize) -> usize {
    if child_count == 0 { return 1; }
    let numeric = number(node, PropertyKey::GridColumns).map(|value| value as usize);
    let count = if let Some(value) = numeric {
        value
    } else {
        let raw = text(node, PropertyKey::GridColumns).unwrap_or("1").trim();
        if let Some(inner) = raw.strip_prefix("repeat(").and_then(|v| v.strip_suffix(')')) {
            inner.split(',').next().unwrap_or("1").trim().parse::<usize>().unwrap_or(1)
        } else {
            raw.split_whitespace().count().max(1)
        }
    };
    count.max(1).min(child_count)
}
fn grid_row_count(node: &LayoutNode<'_>, child_count: usize, columns: usize) -> usize {
    if child_count == 0 { return 1; }
    if let Some(numeric) = number(node, PropertyKey::GridRows) {
        let count = numeric as usize;
        if count > 0 { return count.min(child_count); }
    }
    if let Some(raw) = text(node, PropertyKey::GridRows) {
        let raw = raw.trim();
        let count = if let Some(inner) = raw.strip_prefix("repeat(").and_then(|v| v.strip_suffix(')')) {
            inner.split(',').next().unwrap_or("1").trim().parse::<usize>().unwrap_or(0)
        } else {
            raw.split_whitespace().count()
        };
        if count > 0 { return count.min(child_count); }
    }
    child_count.div_ceil(columns).max(1)
}
fn grow_weight(node: &LayoutNode<'_>) -> f32 {
    number(node, PropertyKey::Grow).unwrap_or(0.0).max(0.0)
}
fn parse_padding_text(value: &str) -> Option<(f32, f32, f32, f32)> {
    let values: Option<Vec<f32>> = value.split_whitespace().map(|part| {
        let number = part.strip_suffix("px").unwrap_or(part).parse::<f32>().ok()?;
        (number.is_finite() && number >= 0.0).then_some(number)
    }).collect();
    let values = values?;
    match values.as_slice() {
        [all] => Some((*all, *all, *all, *all)),
        [vertical, horizontal] => Some((*vertical, *horizontal, *vertical, *horizontal)),
        [top, horizontal, bottom] => Some((*top, *horizontal, *bottom, *horizontal)),
        [top, right, bottom, left] => Some((*top, *right, *bottom, *left)),
        _ => None,
    }
}

fn padding(node: &LayoutNode<'_>) -> (f32, f32, f32, f32) {
    match read_property(node, PropertyKey::Pad) {
        Some(LayoutValue::Number(value)) => (*value, *value, *value, *value),
        Some(LayoutValue::Pair(vertical, horizontal)) => (*vertical, *horizontal, *vertical, *horizontal),
        Some(LayoutValue::Text(value)) => parse_padding_text(value).unwrap_or((0.0, 0.0, 0.0, 0.0)),
        Some(LayoutValue::OwnedText(value)) => parse_padding_text(value).unwrap_or((0.0, 0.0, 0.0, 0.0)),
        _ => (0.0, 0.0, 0.0, 0.0),
    }
}
fn is_row(node: &LayoutNode<'_>) -> bool {
    match node.kind {
        NodeKind::Row | NodeKind::Rich => true,
        NodeKind::Flex => text(node, PropertyKey::Direction) == Some("row"),
        _ => false,
    }
}
fn is_displayed(node: &LayoutNode<'_>) -> bool {
    text(node, PropertyKey::Display) != Some("none")
}
fn is_column(node: &LayoutNode<'_>) -> bool {
    match node.kind {
        NodeKind::Box | NodeKind::Col | NodeKind::Form | NodeKind::Prose => true,
        NodeKind::Flex => text(node, PropertyKey::Direction) != Some("row"),
        _ => false,
    }
}
fn pack_offset(mode: &str, free: f32, child_count: usize) -> (f32, f32) {
    if child_count == 0 { return (0.0, 0.0); }
    match mode {
        "center" => (free.max(0.0) / 2.0, 0.0),
        "end" => (free.max(0.0), 0.0),
        "between" if child_count > 1 => (0.0, free.max(0.0) / (child_count - 1) as f32),
        "around" => {
            let unit = free.max(0.0) / child_count as f32;
            (unit / 2.0, unit)
        }
        "evenly" => {
            let unit = free.max(0.0) / (child_count + 1) as f32;
            (unit, unit)
        }
        _ => (0.0, 0.0),
    }
}

fn layout_value_from_view<'data>(
    view: &SceneGraphView<'data>,
    value: &PropertyValueView<'data>,
) -> Result<Option<LayoutValue<'data>>, LayoutError> {
    match value {
        PropertyValueView::F32(value) => Ok(Some(LayoutValue::Number(*value))),
        PropertyValueView::DimPair(a, b) => Ok(Some(LayoutValue::Pair(*a, *b))),
        PropertyValueView::StringRef(value) => Ok(Some(LayoutValue::Text(value))),
        PropertyValueView::Rgba(_) => Ok(None),
        PropertyValueView::TokenRef(index) => {
            let resolved = view.resolve_theme_token(*index).ok_or(LayoutError::InvalidProperty)?;
            layout_value_from_view(view, &resolved)
        }
        PropertyValueView::SignalRef(index) => {
            let signal = view.signals().get(*index as usize).ok_or(LayoutError::InvalidProperty)?;
            if signal.kind != 2 { return Err(LayoutError::InvalidSignalKind); }
            Ok(Some(LayoutValue::Number(signal.current_value)))
        }
        PropertyValueView::Conditional { signal, value } => {
            let signal = view.signals().get(*signal as usize).ok_or(LayoutError::InvalidProperty)?;
            if signal.kind != 1 { return Err(LayoutError::InvalidSignalKind); }
            if signal.current_value == 0.0 { return Ok(None); }
            layout_value_from_view(view, value)
        }
    }
}

fn geometry_property(key: PropertyKey) -> bool {
    matches!(key,
        PropertyKey::Width | PropertyKey::Height |
        PropertyKey::MinWidth | PropertyKey::MaxWidth |
        PropertyKey::MinHeight | PropertyKey::MaxHeight |
        PropertyKey::Gap | PropertyKey::ColumnGap | PropertyKey::RowGap |
        PropertyKey::Pad | PropertyKey::Radius |
        PropertyKey::TranslateX | PropertyKey::TranslateY |
        PropertyKey::OffsetX | PropertyKey::OffsetY |
        PropertyKey::BackdropBlur | PropertyKey::SpacerMin |
        PropertyKey::IntrinsicWidth | PropertyKey::IntrinsicHeight)
}

fn validate_layout_value(key: PropertyKey, value: &LayoutValue<'_>) -> Result<(), LayoutError> {
    match (key, value) {
        (PropertyKey::Pad, LayoutValue::Text(text)) => {
            if parse_padding_text(text).is_none() {
                return Err(LayoutError::UnsupportedLengthUnit);
            }
        }
        (key, LayoutValue::Text(text)) if geometry_property(key) => {
            let text = text.trim();
            if text != "auto" && parse_length_text(text).is_none() {
                return Err(LayoutError::UnsupportedLengthUnit);
            }
        }
        (PropertyKey::Pad, LayoutValue::OwnedText(text)) => {
            if parse_padding_text(text).is_none() {
                return Err(LayoutError::UnsupportedLengthUnit);
            }
        }
        (key, LayoutValue::OwnedText(text)) if geometry_property(key) => {
            let text = text.trim();
            if text != "auto" && parse_length_text(text).is_none() {
                return Err(LayoutError::UnsupportedLengthUnit);
            }
        }
        _ => {}
    }
    Ok(())
}

fn from_view<'view, 'data>(view: &'view SceneGraphView<'data>) -> Result<Vec<LayoutNode<'data>>, LayoutError> {
    let mut result = Vec::with_capacity(view.nodes().len());
    for node in view.nodes() {
        let mut props = Vec::new();
        for prop in view.properties_for(node) {
            if !is_layout_property(prop.key) { continue; }
            let Some(value) = layout_value_from_view(view, &prop.value)? else { continue; };
            validate_layout_value(prop.key, &value)?;
            props.push(LayoutProperty { key: prop.key, value });
        }
        result.push(LayoutNode { kind: node.kind, props, children: node.children.clone() });
    }
    Ok(result)
}


fn is_layout_property(key: PropertyKey) -> bool {
    matches!(key,
        PropertyKey::Width | PropertyKey::Height |
        PropertyKey::MinWidth | PropertyKey::MaxWidth |
        PropertyKey::MinHeight | PropertyKey::MaxHeight |
        PropertyKey::Grow | PropertyKey::Shrink |
        PropertyKey::Pack | PropertyKey::Align |
        PropertyKey::Gap | PropertyKey::ColumnGap | PropertyKey::RowGap |
        PropertyKey::Pad | PropertyKey::Direction |
        PropertyKey::IntrinsicWidth | PropertyKey::IntrinsicHeight |
        PropertyKey::Anchor | PropertyKey::Offset | PropertyKey::OffsetX |
        PropertyKey::OffsetY | PropertyKey::SpacerMin |
        PropertyKey::GridColumns | PropertyKey::GridRows | PropertyKey::Display)
}

fn layout_value_from_view_with_signals<'data>(
    view: &SceneGraphView<'data>,
    value: &PropertyValueView<'data>,
    signal_values: &[f32],
) -> Result<Option<LayoutValue<'data>>, LayoutError> {
    let signal_value = |index: u32| -> Result<f32, LayoutError> {
        let signal = view.signals().get(index as usize).ok_or(LayoutError::InvalidProperty)?;
        if signal.kind != 1 && signal.kind != 2 {
            return Err(LayoutError::InvalidSignalKind);
        }
        signal_values.get(index as usize).copied().ok_or(LayoutError::InvalidProperty)
    };
    match value {
        PropertyValueView::SignalRef(index) => Ok(Some(LayoutValue::Number(signal_value(*index)?))),
        PropertyValueView::Conditional { signal, value } => {
            if signal_value(*signal)? == 0.0 { return Ok(None); }
            layout_value_from_view_with_signals(view, value, signal_values)
        }
        PropertyValueView::TokenRef(index) => {
            let value = view.resolve_theme_token(*index).ok_or(LayoutError::InvalidProperty)?;
            layout_value_from_view_with_signals(view, &value, signal_values)
        }
        _ => layout_value_from_view(view, value),
    }
}

fn layout_value_from_owned<'data>(
    view: &SceneGraphView<'data>,
    value: &PropertyValue,
) -> Result<Option<LayoutValue<'data>>, LayoutError> {
    match value {
        PropertyValue::F32(value) => Ok(Some(LayoutValue::Number(*value))),
        PropertyValue::DimPair(a, b) => Ok(Some(LayoutValue::Pair(*a, *b))),
        PropertyValue::String(value) => Ok(Some(LayoutValue::OwnedText(value.clone()))),
        PropertyValue::TokenRef(index) => {
            let resolved = view.resolve_theme_token(*index).ok_or(LayoutError::InvalidProperty)?;
            layout_value_from_view(view, &resolved)
        }
        PropertyValue::Rgba(_) => Ok(None),
    }
}

/// Compute a frame against immutable SGBIN plus a borrowed list of dynamic
/// property overrides and signal values. The base byte buffer is never changed.
pub(crate) fn compute_layout_with_overrides<'data>(
    view: &SceneGraphView<'data>,
    property_overrides: &[(usize, PropertyKey, PropertyValue)],
    signal_overrides: &[(u32, f32)],
    constraints: Constraints,
) -> Result<LayoutResult, LayoutError> {
    // Materialize the signal values once: property binding resolution is then
    // O(1) per reference instead of rescanning a sparse override vector.
    let mut signal_values: Vec<f32> = view.signals().iter()
        .map(|signal| signal.current_value).collect();
    for (index, value) in signal_overrides {
        let slot = signal_values.get_mut(*index as usize)
            .ok_or(LayoutError::InvalidProperty)?;
        if !value.is_finite() {
            return Err(LayoutError::NonFiniteMeasurement);
        }
        *slot = *value;
    }

    // Bucket node-local properties once, keeping the total preprocessing
    // O(N + P) rather than filtering all patches for every node.
    let mut overrides_by_node: Vec<Vec<(PropertyKey, PropertyValue)>> =
        (0..view.nodes().len()).map(|_| Vec::new()).collect();
    for (target, key, value) in property_overrides {
        if !is_layout_property(*key) { continue; }
        let bucket = overrides_by_node.get_mut(*target)
            .ok_or(LayoutError::InvalidProperty)?;
        bucket.push((*key, value.clone()));
    }

    let mut nodes = Vec::with_capacity(view.nodes().len());
    for (index, node) in view.nodes().iter().enumerate() {
        let mut props = Vec::new();
        for prop in view.properties_for(node) {
            if !is_layout_property(prop.key) { continue; }
            let Some(value) = layout_value_from_view_with_signals(
                view, &prop.value, &signal_values,
            )? else { continue; };
            props.push(LayoutProperty { key: prop.key, value });
        }
        for (key, value) in &overrides_by_node[index] {
            let Some(value) = layout_value_from_owned(view, value)? else { continue; };
            props.retain(|property| property.key != *key);
            props.push(LayoutProperty { key: *key, value });
        }
        nodes.push(LayoutNode { kind: node.kind, props, children: node.children.clone() });
    }
    compute_layout_nodes(&nodes, constraints)
}

pub fn compute_layout(view: &SceneGraphView<'_>, constraints: Constraints) -> Result<LayoutResult, LayoutError> {
    let nodes = from_view(view)?;
    compute_layout_nodes(&nodes, constraints)
}

/// Shared implementation used by the base SGBIN tree and the hybrid overlay tree.
pub(crate) fn compute_layout_nodes(
    nodes: &[LayoutNode<'_>],
    root_constraints: Constraints,
) -> Result<LayoutResult, LayoutError> {
    if nodes.is_empty() { return Err(LayoutError::InvalidTree); }
    if !root_constraints.min_w.is_finite() || !root_constraints.max_w.is_finite() ||
        !root_constraints.min_h.is_finite() || !root_constraints.max_h.is_finite() ||
        root_constraints.min_w < 0.0 || root_constraints.min_h < 0.0 ||
        root_constraints.min_w > root_constraints.max_w ||
        root_constraints.min_h > root_constraints.max_h {
        return Err(LayoutError::InvalidConstraints);
    }

    // Validate preorder structure and establish that every node has one parent.
    let mut parent_count = vec![0u8; nodes.len()];
    for (index, node) in nodes.iter().enumerate() {
        for child in &node.children {
            if *child <= index || *child >= nodes.len() || parent_count[*child] != 0 {
                return Err(LayoutError::InvalidTree);
            }
            parent_count[*child] = 1;
        }
    }
    if parent_count[0] != 0 || parent_count.iter().skip(1).any(|count| *count != 1) {
        return Err(LayoutError::InvalidTree);
    }
    for node in nodes.iter().filter(|node| node.kind == NodeKind::Grid) {
        if !equal_fraction_tracks(node, PropertyKey::GridColumns) ||
            !equal_fraction_tracks(node, PropertyKey::GridRows) {
            return Err(LayoutError::UnsupportedGridTracks);
        }
    }

    // Pass 1: constraints down.
    let mut constraints = vec![root_constraints; nodes.len()];
    for index in 0..nodes.len() {
        let parent = &nodes[index];
        let active_children: Vec<(usize, usize)> = parent.children.iter().enumerate()
            .filter_map(|(position, child)| is_displayed(&nodes[*child]).then_some((position, *child)))
            .collect();
        let (pad_top, pad_right, pad_bottom, pad_left) = padding(parent);
        let child_max_w = (constraints[index].max_w - pad_left - pad_right).max(0.0);
        let child_max_h = (constraints[index].max_h - pad_top - pad_bottom).max(0.0);
        let mut child_constraints = Constraints {
            min_w: 0.0, max_w: child_max_w, min_h: 0.0, max_h: child_max_h,
        };
        if let Some(width) = number(parent, PropertyKey::Width) {
            if width.is_finite() { child_constraints.max_w = child_constraints.max_w.min(width.max(0.0)); }
        }
        if let Some(height) = number(parent, PropertyKey::Height) {
            if height.is_finite() { child_constraints.max_h = child_constraints.max_h.min(height.max(0.0)); }
        }
        let row_parent = is_row(parent);
        let column_parent = is_column(parent);
        let main_gap = gap(parent, row_parent);
        let mut child_constraints_list = vec![child_constraints; parent.children.len()];

        // Grid tracks are resolved in constraints-down. The supported subset
        // is equal 1fr tracks; when the parent is auto-sized, each child must
        // expose a definite/intrinsic base on that axis, otherwise this subset
        // cannot be measured without a speculative second layout pass.
        if parent.kind == NodeKind::Grid && !parent.children.is_empty() {
            let columns = grid_column_count(parent, active_children.len());
            let rows = grid_row_count(parent, active_children.len(), columns);
            let col_gap = number(parent, PropertyKey::ColumnGap)
                .or_else(|| number(parent, PropertyKey::Gap)).unwrap_or(0.0).max(0.0);
            let row_gap = number(parent, PropertyKey::RowGap)
                .or_else(|| number(parent, PropertyKey::Gap)).unwrap_or(0.0).max(0.0);

            let mut max_intrinsic_width = 0.0f32;
            let mut max_intrinsic_height = 0.0f32;
            for (_, child) in &active_children {
                let child_node = &nodes[*child];
                let width = number(child_node, PropertyKey::Width)
                    .or_else(|| number(child_node, PropertyKey::IntrinsicWidth))
                    .or_else(|| (child_node.kind == NodeKind::Spacer).then_some(0.0));
                let height = number(child_node, PropertyKey::Height)
                    .or_else(|| number(child_node, PropertyKey::IntrinsicHeight))
                    .or_else(|| (child_node.kind == NodeKind::Spacer).then_some(0.0));
                max_intrinsic_width = max_intrinsic_width.max(width.ok_or(LayoutError::UnsupportedGridTracks)?);
                max_intrinsic_height = max_intrinsic_height.max(height.ok_or(LayoutError::UnsupportedGridTracks)?);
            }

            let definite_width = number(parent, PropertyKey::Width).or_else(|| {
                (constraints[index].min_w == constraints[index].max_w)
                    .then_some(constraints[index].max_w)
            });
            let definite_height = number(parent, PropertyKey::Height).or_else(|| {
                (constraints[index].min_h == constraints[index].max_h)
                    .then_some(constraints[index].max_h)
            });
            let track_width = if let Some(extent) = definite_width {
                (extent - pad_left - pad_right - col_gap * columns.saturating_sub(1) as f32)
                    .max(0.0) / columns as f32
            } else {
                max_intrinsic_width
            };
            let track_height = if let Some(extent) = definite_height {
                (extent - pad_top - pad_bottom - row_gap * rows.saturating_sub(1) as f32)
                    .max(0.0) / rows as f32
            } else {
                max_intrinsic_height
            };
            if !track_width.is_finite() || !track_height.is_finite() {
                return Err(LayoutError::NonFiniteMeasurement);
            }

            for (position, (original_position, child)) in active_children.iter().enumerate() {
                let child_node = &nodes[*child];
                let column = position % columns;
                let row = (position / columns).min(rows - 1);
                let child_align = text(child_node, PropertyKey::Align)
                    .or_else(|| text(parent, PropertyKey::Align)).unwrap_or("stretch");
                let stretch = child_align == "stretch";
                let child_constraints = &mut child_constraints_list[*original_position];
                if stretch && number(child_node, PropertyKey::Width).is_none() {
                    child_constraints.min_w = track_width;
                    child_constraints.max_w = track_width;
                }
                if stretch && number(child_node, PropertyKey::Height).is_none() {
                    child_constraints.min_h = track_height;
                    child_constraints.max_h = track_height;
                }
                let _ = (column, row);
            }
        }

        let total_grow = active_children.iter()
            .map(|(_, child)| grow_weight(&nodes[*child])).sum::<f32>();
        if total_grow > 0.0 {
            let main_extent = (if row_parent {
                number(parent, PropertyKey::Width).or_else(|| {
                    (constraints[index].max_w < 16_777_216.0).then_some(constraints[index].max_w)
                })
            } else if column_parent {
                number(parent, PropertyKey::Height).or_else(|| {
                    (constraints[index].min_h == constraints[index].max_h)
                        .then_some(constraints[index].max_h)
                })
            } else {
                None
            }).ok_or(LayoutError::UnsupportedGrow)?;

            let (pad_before, pad_after) = if row_parent {
                (pad_left, pad_right)
            } else {
                (pad_top, pad_bottom)
            };
            let available = (main_extent - pad_before - pad_after
                - main_gap * active_children.len().saturating_sub(1) as f32).max(0.0);
            let mut bases = Vec::with_capacity(active_children.len());
            for (_, child) in &active_children {
                let child_node = &nodes[*child];
                let base = if child_node.kind == NodeKind::Spacer {
                    Some(number(child_node, PropertyKey::SpacerMin).unwrap_or(0.0))
                } else if row_parent {
                    number(child_node, PropertyKey::Width)
                        .or_else(|| number(child_node, PropertyKey::IntrinsicWidth))
                } else {
                    number(child_node, PropertyKey::Height)
                        .or_else(|| number(child_node, PropertyKey::IntrinsicHeight))
                };
                if number(child_node, if row_parent { PropertyKey::MinWidth } else { PropertyKey::MinHeight }).is_some() ||
                    number(child_node, if row_parent { PropertyKey::MaxWidth } else { PropertyKey::MaxHeight }).is_some() {
                    return Err(LayoutError::UnsupportedGrow);
                }
                bases.push(base.ok_or(LayoutError::UnsupportedGrow)?);
            }
            let base_total = bases.iter().sum::<f32>();
            let free = available - base_total;
            if !free.is_finite() || free < -0.001 {
                return Err(LayoutError::UnsupportedGrow);
            }
            for (position, (original_position, child)) in active_children.iter().enumerate() {
                let weight = grow_weight(&nodes[*child]);
                if weight == 0.0 { continue; }
                let target = bases[position] + free.max(0.0) * weight / total_grow;
                let target = if target.is_finite() { target } else { return Err(LayoutError::NonFiniteMeasurement); };
                let child_constraints = &mut child_constraints_list[*original_position];
                if row_parent {
                    child_constraints.min_w = target;
                    child_constraints.max_w = target;
                } else {
                    child_constraints.min_h = target;
                    child_constraints.max_h = target;
                }
            }
        }

        // Definite cross-axis sizes are also passed down before measurement;
        // the size-up pass never mutates a child's measured size.
        for (position, child) in parent.children.iter().enumerate() {
            if !is_displayed(&nodes[*child]) { continue; }
            let child_node = &nodes[*child];
            let child_align = text(child_node, PropertyKey::Align)
                .or_else(|| text(parent, PropertyKey::Align)).unwrap_or("stretch");
            if child_align != "stretch" { continue; }
            if row_parent && number(parent, PropertyKey::Height).is_some() &&
                number(child_node, PropertyKey::Height).is_none() {
                let target = (number(parent, PropertyKey::Height).unwrap_or(0.0) - pad_top - pad_bottom).max(0.0);
                child_constraints_list[position].min_h = target;
                child_constraints_list[position].max_h = target;
            } else if column_parent && number(parent, PropertyKey::Width).is_some() &&
                number(child_node, PropertyKey::Width).is_none() {
                let target = (number(parent, PropertyKey::Width).unwrap_or(0.0) - pad_left - pad_right).max(0.0);
                child_constraints_list[position].min_w = target;
                child_constraints_list[position].max_w = target;
            }
        }

        for (position, child) in parent.children.iter().enumerate() {
            constraints[*child] = child_constraints_list[position];
        }
    }

    // Pass 2: sizes up, then child-local placement by the parent.
    let mut sizes = vec![(0.0f32, 0.0f32); nodes.len()];
    let mut boxes = vec![LayoutBox { node_index: 0, x: 0.0, y: 0.0, width: 0.0, height: 0.0 }; nodes.len()];

    for index in (0..nodes.len()).rev() {
        let node = &nodes[index];
        if !is_displayed(node) {
            sizes[index] = (0.0, 0.0);
            boxes[index] = LayoutBox { node_index: index, x: 0.0, y: 0.0, width: 0.0, height: 0.0 };
            continue;
        }
        let (pad_top, pad_right, pad_bottom, pad_left) = padding(node);
        let children: Vec<usize> = node.children.iter().copied()
            .filter(|child| is_displayed(&nodes[*child])).collect();
        let row = is_row(node);
        let column = is_column(node);
        let is_grid = node.kind == NodeKind::Grid;
        let is_stack = node.kind == NodeKind::Stack;
        let is_pin = node.kind == NodeKind::Pin;
        let spacing = gap(node, row);
        let (child_w_sum, child_h_sum, max_child_w, max_child_h) = children.iter().fold(
            (0.0f32, 0.0f32, 0.0f32, 0.0f32),
            |(sum_w, sum_h, max_w, max_h), child| {
                let (w, h) = sizes[*child];
                (sum_w + w, sum_h + h, max_w.max(w), max_h.max(h))
            },
        );
        let horizontal_padding = pad_left + pad_right;
        let vertical_padding = pad_top + pad_bottom;
        let intrinsic_w = number(node, PropertyKey::IntrinsicWidth).unwrap_or(0.0);
        let intrinsic_h = number(node, PropertyKey::IntrinsicHeight).unwrap_or(0.0);

        let grid_columns = if is_grid { grid_column_count(node, children.len()) } else { 1 };
        let grid_rows = if is_grid { grid_row_count(node, children.len(), grid_columns) } else { 1 };
        let grid_column_gap = number(node, PropertyKey::ColumnGap)
            .or_else(|| number(node, PropertyKey::Gap)).unwrap_or(0.0).max(0.0);
        let grid_row_gap = number(node, PropertyKey::RowGap)
            .or_else(|| number(node, PropertyKey::Gap)).unwrap_or(0.0).max(0.0);
        let mut grid_column_sizes = vec![0.0f32; grid_columns];
        let mut grid_row_sizes = vec![0.0f32; grid_rows];
        if is_grid {
            for (position, child) in children.iter().enumerate() {
                let (child_width, child_height) = sizes[*child];
                let column_index = position % grid_columns;
                let row_index = (position / grid_columns).min(grid_rows - 1);
                grid_column_sizes[column_index] = grid_column_sizes[column_index].max(child_width);
                grid_row_sizes[row_index] = grid_row_sizes[row_index].max(child_height);
            }
            // The converter admits only equal 1fr track definitions to this
            // layout path. Equal tracks must start with equal intrinsic bases,
            // not per-column/per-row maxima.
            if text(node, PropertyKey::GridColumns).is_some() ||
                number(node, PropertyKey::GridColumns).is_some() {
                let max_track = grid_column_sizes.iter().copied().fold(0.0f32, f32::max);
                grid_column_sizes.fill(max_track);
            }
            if text(node, PropertyKey::GridRows).is_some() ||
                number(node, PropertyKey::GridRows).is_some() {
                let max_track = grid_row_sizes.iter().copied().fold(0.0f32, f32::max);
                grid_row_sizes.fill(max_track);
            }
        }
        let grid_intrinsic_width = grid_column_sizes.iter().sum::<f32>()
            + grid_column_gap * grid_columns.saturating_sub(1) as f32;
        let grid_intrinsic_height = grid_row_sizes.iter().sum::<f32>()
            + grid_row_gap * grid_rows.saturating_sub(1) as f32;
        let natural_w = if row {
            intrinsic_w.max(child_w_sum + spacing * children.len().saturating_sub(1) as f32) + horizontal_padding
        } else if column {
            intrinsic_w.max(max_child_w) + horizontal_padding
        } else if is_grid {
            grid_intrinsic_width + horizontal_padding
        } else {
            intrinsic_w.max(max_child_w) + horizontal_padding
        };
        let natural_h = if row {
            intrinsic_h.max(max_child_h) + vertical_padding
        } else if column {
            intrinsic_h.max(child_h_sum + spacing * children.len().saturating_sub(1) as f32) + vertical_padding
        } else if is_grid {
            grid_intrinsic_height + vertical_padding
        } else {
            intrinsic_h.max(max_child_h) + vertical_padding
        };

        let min_w = number(node, PropertyKey::MinWidth).unwrap_or(constraints[index].min_w)
            .max(constraints[index].min_w);
        let max_w = number(node, PropertyKey::MaxWidth).unwrap_or(constraints[index].max_w)
            .min(constraints[index].max_w);
        let min_h = number(node, PropertyKey::MinHeight).unwrap_or(constraints[index].min_h)
            .max(constraints[index].min_h);
        let max_h = number(node, PropertyKey::MaxHeight).unwrap_or(constraints[index].max_h)
            .min(constraints[index].max_h);
        if [natural_w, natural_h, min_w, max_w, min_h, max_h].iter().any(|value| !value.is_finite()) ||
            min_w > max_w || min_h > max_h {
            return Err(LayoutError::NonFiniteMeasurement);
        }
        let width = clamp(number(node, PropertyKey::Width).unwrap_or(natural_w), min_w, max_w);
        let height = clamp(number(node, PropertyKey::Height).unwrap_or(natural_h), min_h, max_h);
        sizes[index] = (width, height);

        if is_grid {
            let available_width = (width - horizontal_padding
                - grid_column_gap * grid_columns.saturating_sub(1) as f32).max(0.0);
            let available_height = (height - vertical_padding
                - grid_row_gap * grid_rows.saturating_sub(1) as f32).max(0.0);
            let extra_width = (available_width - grid_column_sizes.iter().sum::<f32>()).max(0.0)
                / grid_columns as f32;
            let extra_height = (available_height - grid_row_sizes.iter().sum::<f32>()).max(0.0)
                / grid_rows as f32;
            for (position, child) in children.iter().enumerate() {
                let column_index = position % grid_columns;
                let row_index = (position / grid_columns).min(grid_rows - 1);
                let mut x = pad_left + grid_column_gap * column_index as f32;
                let mut y = pad_top + grid_row_gap * row_index as f32;
                for column_before in 0..column_index {
                    x += grid_column_sizes[column_before] + extra_width;
                }
                for row_before in 0..row_index {
                    y += grid_row_sizes[row_before] + extra_height;
                }
                let (child_width, child_height) = sizes[*child];
                boxes[*child] = LayoutBox {
                    node_index: *child, x, y, width: child_width, height: child_height,
                };
            }
        } else if row || column {
            let content_main = if row { width - horizontal_padding } else { height - vertical_padding };
            let children_main = if row { child_w_sum } else { child_h_sum };
            let base_gaps = spacing * children.len().saturating_sub(1) as f32;
            let free = (content_main - children_main - base_gaps).max(0.0);
            let pack = text(node, PropertyKey::Pack).unwrap_or("start");
            let (leading, extra_gap) = pack_offset(pack, free, children.len());
            let parent_align = text(node, PropertyKey::Align).unwrap_or("stretch");
            let mut cursor = leading;

            for child in &children {
                let (child_width, child_height) = sizes[*child];
                let child_align = text(&nodes[*child], PropertyKey::Align).unwrap_or(parent_align);
                let cross_limit = if row { height - vertical_padding } else { width - horizontal_padding };
                let cross_free = if row { cross_limit - child_height } else { cross_limit - child_width };
                let cross = match child_align {
                    "center" => cross_free.max(0.0) / 2.0,
                    "end" => cross_free.max(0.0),
                    _ => 0.0,
                };
                let (x, y) = if row {
                    (pad_left + cursor, pad_top + cross)
                } else {
                    (pad_left + cross, pad_top + cursor)
                };
                sizes[*child] = (child_width, child_height);
                boxes[*child] = LayoutBox {
                    node_index: *child, x, y, width: child_width, height: child_height,
                };
                cursor += if row { child_width } else { child_height };
                cursor += spacing + extra_gap;
            }
        } else if is_stack || is_pin {
            let align = if is_pin {
                text(node, PropertyKey::Anchor).unwrap_or("center")
            } else {
                text(node, PropertyKey::Align).unwrap_or("top_left")
            };
            let (tuple_offset_x, tuple_offset_y) = match read_property(node, PropertyKey::Offset) {
                Some(LayoutValue::Pair(x, y)) => (*x, *y),
                _ => (0.0, 0.0),
            };
            let offset_x = if is_pin {
                number(node, PropertyKey::OffsetX).unwrap_or(tuple_offset_x)
            } else { 0.0 };
            let offset_y = if is_pin {
                number(node, PropertyKey::OffsetY).unwrap_or(tuple_offset_y)
            } else { 0.0 };
            for child in &children {
                let (child_width, child_height) = sizes[*child];
                let free_x = (width - horizontal_padding - child_width).max(0.0);
                let free_y = (height - vertical_padding - child_height).max(0.0);
                let (horizontal, vertical) = match align {
                    "top_left" => (0.0, 0.0),
                    "top_center" => (free_x / 2.0, 0.0),
                    "top_right" => (free_x, 0.0),
                    "center_left" => (0.0, free_y / 2.0),
                    "center" | "center_center" => (free_x / 2.0, free_y / 2.0),
                    "center_right" => (free_x, free_y / 2.0),
                    "bottom_left" => (0.0, free_y),
                    "bottom_center" => (free_x / 2.0, free_y),
                    "bottom_right" => (free_x, free_y),
                    "top" => (free_x / 2.0, 0.0),
                    "bottom" => (free_x / 2.0, free_y),
                    "left" => (0.0, free_y / 2.0),
                    "right" => (free_x, free_y / 2.0),
                    _ => (0.0, 0.0),
                };
                boxes[*child] = LayoutBox {
                    node_index: *child,
                    x: pad_left + horizontal + offset_x,
                    y: pad_top + vertical + offset_y,
                    width: child_width,
                    height: child_height,
                };
            }
        } else {
            // Compositor wrappers and vector groups are layout-transparent;
            // their children share the wrapper's content origin.
            for child in &children {
                let (child_width, child_height) = sizes[*child];
                boxes[*child] = LayoutBox {
                    node_index: *child, x: pad_left, y: pad_top,
                    width: child_width, height: child_height,
                };
            }
        }
        boxes[index] = LayoutBox { node_index: index, x: 0.0, y: 0.0, width, height };
    }
    Ok(LayoutResult { boxes })
}

#[cfg(test)]
mod tests {
    use crate::{NodeKind, Property, PropertyKey, PropertyValue, ResolvedDocument, SceneNode};
    use crate::sgbin_writer::write_sgbin;
    use crate::sgbin::SceneGraphView;
    use super::*;

    fn number_prop(key: PropertyKey, value: f32) -> Property {
        Property::literal(key, PropertyValue::F32(value))
    }

    #[test]
    fn row_layout_measures_children_and_applies_gap() {
        let mut root = SceneNode::new(NodeKind::Row);
        root.set_property(number_prop(PropertyKey::Gap, 4.0));
        for _ in 0..2 {
            let mut item = SceneNode::new(NodeKind::Box);
            item.set_property(number_prop(PropertyKey::Width, 10.0));
            item.set_property(number_prop(PropertyKey::Height, 5.0));
            root.children.push(item);
        }
        let bytes = write_sgbin(&ResolvedDocument::new(root)).expect("write");
        let view = SceneGraphView::parse_zero_copy(&bytes).expect("parse");
        let result = compute_layout(&view, Constraints::default()).expect("layout");
        assert_eq!(result.boxes[0].width, 24.0);
        assert_eq!(result.boxes[1].x, 0.0);
        assert_eq!(result.boxes[2].x, 14.0);
    }

    #[test]
    fn grow_spacers_absorb_remaining_main_axis_space() {
        let mut root = SceneNode::new(NodeKind::Row);
        root.set_property(number_prop(PropertyKey::Width, 100.0));
        root.set_property(number_prop(PropertyKey::Height, 20.0));

        let mut leading = SceneNode::new(NodeKind::Spacer);
        leading.set_property(number_prop(PropertyKey::Grow, 1.0));
        let mut item = SceneNode::new(NodeKind::Box);
        item.set_property(number_prop(PropertyKey::Width, 20.0));
        item.set_property(number_prop(PropertyKey::Height, 10.0));
        let mut trailing = SceneNode::new(NodeKind::Spacer);
        trailing.set_property(number_prop(PropertyKey::Grow, 1.0));
        root.children.extend([leading, item, trailing]);

        let bytes = write_sgbin(&ResolvedDocument::new(root)).expect("write");
        let view = SceneGraphView::parse_zero_copy(&bytes).expect("parse");
        let result = compute_layout(&view, Constraints::default()).expect("layout");
        assert_eq!(result.boxes[1].width, 40.0);
        assert_eq!(result.boxes[2].x, 40.0);
        assert_eq!(result.boxes[3].x, 60.0);
        assert_eq!(result.boxes[3].width, 40.0);
    }

    #[test]
    fn grid_uses_explicit_columns_and_independent_axis_gaps() {
        let mut root = SceneNode::new(NodeKind::Grid);
        root.set_property(Property::literal(PropertyKey::GridColumns,
            PropertyValue::String("repeat(2, 1fr)".into())));
        root.set_property(number_prop(PropertyKey::ColumnGap, 4.0));
        root.set_property(number_prop(PropertyKey::RowGap, 4.0));
        root.set_property(number_prop(PropertyKey::Width, 100.0));
        root.set_property(number_prop(PropertyKey::Height, 40.0));
        for _ in 0..4 {
            let mut item = SceneNode::new(NodeKind::Box);
            item.set_property(number_prop(PropertyKey::Width, 10.0));
            item.set_property(number_prop(PropertyKey::Height, 5.0));
            root.children.push(item);
        }
        let bytes = write_sgbin(&ResolvedDocument::new(root)).expect("write");
        let view = SceneGraphView::parse_zero_copy(&bytes).expect("parse");
        let result = compute_layout(&view, Constraints::default()).expect("layout");
        assert_eq!(result.boxes[1].x, 0.0);
        assert_eq!(result.boxes[2].x, 52.0);
        assert_eq!(result.boxes[3].y, 22.0);
        assert_eq!(result.boxes[4].y, 22.0);
    }

    #[test]
    fn auto_sized_grid_uses_equal_track_widths_without_mutating_child_measurements() {
        let mut root = SceneNode::new(NodeKind::Grid);
        root.set_property(Property::literal(PropertyKey::GridColumns, PropertyValue::F32(2.0)));
        for width in [10.0, 20.0] {
            let mut item = SceneNode::new(NodeKind::Box);
            item.set_property(number_prop(PropertyKey::Width, width));
            item.set_property(number_prop(PropertyKey::Height, 5.0));
            root.children.push(item);
        }
        let bytes = write_sgbin(&ResolvedDocument::new(root)).expect("write");
        let view = SceneGraphView::parse_zero_copy(&bytes).expect("parse");
        let result = compute_layout(&view, Constraints::default()).expect("layout");
        assert_eq!(result.boxes[0].width, 40.0);
        assert_eq!(result.boxes[1].width, 10.0);
        assert_eq!(result.boxes[2].width, 20.0);
        assert_eq!(result.boxes[2].x, 20.0);
    }

    #[test]
    fn relative_grid_track_functions_are_rejected() {
        let mut root = SceneNode::new(NodeKind::Grid);
        root.set_property(Property::literal(PropertyKey::GridColumns,
            PropertyValue::String("repeat(auto-fit, minmax(200px, 1fr))".into())));
        root.children.push(SceneNode::new(NodeKind::Box));
        let bytes = write_sgbin(&ResolvedDocument::new(root)).expect("write");
        let view = SceneGraphView::parse_zero_copy(&bytes).expect("parse");
        assert_eq!(compute_layout(&view, Constraints::default()).err(),
            Some(LayoutError::UnsupportedGridTracks));
    }

    #[test]
    fn layout_resolves_theme_tokens_before_measuring_padding() {
        let mut root = SceneNode::new(NodeKind::Col);
        root.set_property(Property {
            key: PropertyKey::Pad,
            value: PropertyValue::TokenRef(0),
            binding: crate::BindingMode::Token,
        });
        let mut item = SceneNode::new(NodeKind::Box);
        item.set_property(number_prop(PropertyKey::Width, 10.0));
        item.set_property(number_prop(PropertyKey::Height, 5.0));
        root.children.push(item);
        let mut document = ResolvedDocument::new(root);
        document.theme.push(crate::ThemeToken {
            namespace: crate::ThemeNamespace::Space,
            name: "space_card".into(),
            value: PropertyValue::DimPair(4.0, 8.0),
        });
        let bytes = write_sgbin(&document).expect("write");
        let view = SceneGraphView::parse_zero_copy(&bytes).expect("parse");
        let result = compute_layout(&view, Constraints::default()).expect("layout");
        assert_eq!(result.boxes[0].width, 26.0);
        assert_eq!(result.boxes[0].height, 13.0);
    }

    #[test]
    fn rejects_invalid_constraints() {
        assert_eq!(Constraints::new(4.0, 2.0, 0.0, 4.0), Err(LayoutError::InvalidConstraints));
    }
}