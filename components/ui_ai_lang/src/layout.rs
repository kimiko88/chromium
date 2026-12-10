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
use crate::{NodeKind, PropertyKey};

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
    NonFiniteMeasurement,
}

#[derive(Clone, Debug)]
pub(crate) enum LayoutValue<'a> {
    Number(f32),
    Pair(f32, f32),
    Text(&'a str),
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
    node.props.iter().find(|prop| prop.key == key).map(|prop| &prop.value)
}
fn number<'a>(node: &LayoutNode<'a>, key: PropertyKey) -> Option<f32> {
    match read_property(node, key)? {
        LayoutValue::Number(value) => Some(*value),
        LayoutValue::Pair(first, _second) if key == PropertyKey::IntrinsicWidth || key == PropertyKey::Width => Some(*first),
        LayoutValue::Pair(_first, second) if key == PropertyKey::IntrinsicHeight || key == PropertyKey::Height => Some(*second),
        _ => None,
    }
}
fn text<'a>(node: &LayoutNode<'a>, key: PropertyKey) -> Option<&'a str> {
    match read_property(node, key)? { LayoutValue::Text(value) => Some(value), _ => None }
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
fn grid_column_count(node: &LayoutNode<'_>, child_count: usize) -> usize {
    if child_count == 0 { return 1; }
    let raw = text(node, PropertyKey::GridColumns).unwrap_or("1").trim();
    let count = if let Some(inner) = raw.strip_prefix("repeat(").and_then(|v| v.strip_suffix(')')) {
        inner.split(',').next().unwrap_or("1").trim().parse::<usize>().unwrap_or(1)
    } else {
        raw.split_whitespace().count().max(1)
    };
    count.max(1).min(child_count)
}
fn grid_row_count(node: &LayoutNode<'_>, child_count: usize, columns: usize) -> usize {
    if child_count == 0 { return 1; }
    if let Some(raw) = text(node, PropertyKey::GridRows) {
        let raw = raw.trim();
        let count = if let Some(inner) = raw.strip_prefix("repeat(").and_then(|v| v.strip_suffix(')')) {
            inner.split(',').next().unwrap_or("1").trim().parse::<usize>().unwrap_or(0)
        } else {
            raw.split_whitespace().count()
        };
        if count > 0 { return count.max(1).min(child_count); }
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

fn from_view<'view, 'data>(view: &'view SceneGraphView<'data>) -> Result<Vec<LayoutNode<'data>>, LayoutError> {
    let mut result = Vec::with_capacity(view.nodes().len());
    for node in view.nodes() {
        let mut props = Vec::new();
        for prop in view.properties_for(node) {
            let value = match &prop.value {
                PropertyValueView::F32(value) => LayoutValue::Number(*value),
                PropertyValueView::DimPair(a, b) => LayoutValue::Pair(*a, *b),
                PropertyValueView::StringRef(value) => LayoutValue::Text(value),
                PropertyValueView::SignalRef(index) => {
                    let signal = view.signals().get(*index as usize).ok_or(LayoutError::InvalidProperty)?;
                    LayoutValue::Number(signal.current_value)
                }
                PropertyValueView::Rgba(_) | PropertyValueView::TokenRef(_) => continue,
            };
            props.push(LayoutProperty { key: prop.key, value });
        }
        result.push(LayoutNode { kind: node.kind, props, children: node.children.clone() });
    }
    Ok(result)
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

    // Pass 1: constraints down.
    let mut constraints = vec![root_constraints; nodes.len()];
    for index in 0..nodes.len() {
        let parent = &nodes[index];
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
        for child in &parent.children { constraints[*child] = child_constraints; }
    }

    // Pass 2: sizes up, then child-local placement by the parent.
    let mut sizes = vec![(0.0f32, 0.0f32); nodes.len()];
    let mut boxes = vec![LayoutBox { node_index: 0, x: 0.0, y: 0.0, width: 0.0, height: 0.0 }; nodes.len()];
    for index in (0..nodes.len()).rev() {
        let node = &nodes[index];
        let (pad_top, pad_right, pad_bottom, pad_left) = padding(node);
        let spacing = gap(node);
        let children = &node.children;
        let row = is_row(node);
        let column = is_column(node);
        let (child_w_sum, child_h_sum, max_child_w, max_child_h) = children.iter().fold(
            (0.0f32, 0.0f32, 0.0f32, 0.0f32),
            |(sum_w, sum_h, max_w, max_h), child| {
                let (w, h) = sizes[*child];
                (sum_w + w, sum_h + h, max_w.max(w), max_h.max(h))
            },
        );
        let gaps = spacing * children.len().saturating_sub(1) as f32;
        let intrinsic_w = number(node, PropertyKey::IntrinsicWidth).unwrap_or(0.0);
        let intrinsic_h = number(node, PropertyKey::IntrinsicHeight).unwrap_or(0.0);
        let horizontal_padding = pad_left + pad_right;
        let vertical_padding = pad_top + pad_bottom;
        let natural_w = if row { child_w_sum + gaps + horizontal_padding }
            else if column { max_child_w + horizontal_padding }
            else { intrinsic_w.max(max_child_w) + horizontal_padding };
        let natural_h = if row { max_child_h + vertical_padding }
            else if column { child_h_sum + gaps + vertical_padding }
            else { intrinsic_h.max(max_child_h) + vertical_padding };

        let min_w = number(node, PropertyKey::MinWidth).unwrap_or(constraints[index].min_w).max(constraints[index].min_w);
        let max_w = number(node, PropertyKey::MaxWidth).unwrap_or(constraints[index].max_w).min(constraints[index].max_w);
        let min_h = number(node, PropertyKey::MinHeight).unwrap_or(constraints[index].min_h).max(constraints[index].min_h);
        let max_h = number(node, PropertyKey::MaxHeight).unwrap_or(constraints[index].max_h).min(constraints[index].max_h);
        if [natural_w, natural_h, min_w, max_w, min_h, max_h].iter().any(|v| !v.is_finite()) ||
            min_w > max_w || min_h > max_h {
            return Err(LayoutError::NonFiniteMeasurement);
        }
        let width = clamp(number(node, PropertyKey::Width).unwrap_or(natural_w), min_w, max_w);
        let height = clamp(number(node, PropertyKey::Height).unwrap_or(natural_h), min_h, max_h);
        sizes[index] = (width, height);

        let content_main = if row { width - horizontal_padding } else { height - vertical_padding };
        let children_main = if row { child_w_sum } else { child_h_sum };
        let base_gaps = spacing * children.len().saturating_sub(1) as f32;
        let free = (content_main - children_main - base_gaps).max(0.0);
        let pack = text(node, PropertyKey::Pack).unwrap_or("start");
        let (leading, extra_gap) = pack_offset(pack, free, children.len());
        let align = text(node, PropertyKey::Align).unwrap_or("stretch");
        let mut cursor = leading;
        for child in children {
            let (child_width, child_height) = sizes[*child];
            let cross_free = if row { height - vertical_padding - child_height }
                else { width - horizontal_padding - child_width };
            let cross = match align {
                "center" => cross_free.max(0.0) / 2.0,
                "end" => cross_free.max(0.0),
                _ => 0.0,
            };
            let (x, y) = if row { (pad_left + cursor, pad_top + cross) }
                else if column { (pad_left + cross, pad_top + cursor) }
                else { (pad_left, pad_top) };
            boxes[*child] = LayoutBox { node_index: *child, x, y, width: child_width, height: child_height };
            cursor += if row { child_width } else { child_height };
            cursor += spacing + extra_gap;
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
    fn rejects_invalid_constraints() {
        assert_eq!(Constraints::new(4.0, 2.0, 0.0, 4.0), Err(LayoutError::InvalidConstraints));
    }
}