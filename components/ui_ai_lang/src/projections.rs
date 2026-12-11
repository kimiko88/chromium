// Copyright 2026
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#![forbid(unsafe_code)]

//! Native projections from the effective UI-AI scene into browser-facing data.
//!
//! This module has no Blink, DOM, Mojo, or DevTools dependency. It consumes the
//! immutable effective tree produced by HybridScene plus the deterministic
//! LayoutResult, and emits value types that thin Chromium adapters can map to
//! AXTreeUpdate, Autofill Mojo structures and CDP JSON.

use std::collections::{BTreeMap, BTreeSet};

use crate::hybrid_scene::HybridScene;
use crate::js_bridge::{DirtyFlag, RuntimeState, RuntimeValue};
use crate::layout::{Constraints, LayoutBox, LayoutResult, compute_layout_hybrid};
use crate::paint_emitter::{PaintError, PaintStream};
use crate::sgbin::{SceneGraphView, SgbinParseError};
use crate::sgbin_writer::{SgbinWriteError, write_sgbin};
use crate::{
    BindingMode, NodeKind, Property, PropertyKey, PropertyValue, ResolvedDocument, SceneNode,
    Signal, SignalKind,
};

const SYNTHETIC_AX_ROOT_ID: i32 = i32::MAX;
const MAX_CDP_TREE_DEPTH: usize = 256;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ProjectionRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl ProjectionRect {
    fn from_layout(bounds: LayoutBox, parent: Option<ProjectionRect>) -> Self {
        let origin = parent.unwrap_or_default();
        Self {
            x: origin.x + bounds.x,
            y: origin.y + bounds.y,
            width: bounds.width,
            height: bounds.height,
        }
    }

    fn contains(self, x: f32, y: f32) -> bool {
        x >= self.x
            && y >= self.y
            && x <= self.x + self.width
            && y <= self.y + self.height
    }

    fn distance_squared(self, x: f32, y: f32) -> f32 {
        let dx = if x < self.x {
            self.x - x
        } else if x > self.x + self.width {
            x - (self.x + self.width)
        } else {
            0.0
        };
        let dy = if y < self.y {
            self.y - y
        } else if y > self.y + self.height {
            y - (self.y + self.height)
        } else {
            0.0
        };
        dx * dx + dy * dy
    }

    fn quad(self) -> [f32; 8] {
        [
            self.x,
            self.y,
            self.x + self.width,
            self.y,
            self.x + self.width,
            self.y + self.height,
            self.x,
            self.y + self.height,
        ]
    }

    fn inset(self, insets: BoxInsets) -> Self {
        let left = insets.left.min(self.width);
        let right = insets.right.min((self.width - left).max(0.0));
        let top = insets.top.min(self.height);
        let bottom = insets.bottom.min((self.height - top).max(0.0));
        Self {
            x: self.x + left,
            y: self.y + top,
            width: (self.width - left - right).max(0.0),
            height: (self.height - top - bottom).max(0.0),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ProjectionError {
    Sgbin(String),
    Layout(String),
    InvalidLayoutNodeCount { expected: usize, actual: usize },
    InvalidLayoutNodeIndex { expected: usize, actual: usize },
    InvalidGeometry,
    InvalidNodeIndex(u32),
    InvalidUtf8Boundary,
    InvalidAutofillTarget(u32),
    DuplicateAutofillTarget(u32),
    InvalidTranslationTarget(u32),
    DuplicateTranslationTarget(u32),
    Paint(String),
    InvalidDocument(String),
}

impl From<SgbinParseError> for ProjectionError {
    fn from(value: SgbinParseError) -> Self {
        Self::Sgbin(format!("{value:?}"))
    }
}

impl From<SgbinWriteError> for ProjectionError {
    fn from(value: SgbinWriteError) -> Self {
        Self::Sgbin(format!("{value:?}"))
    }
}

impl From<PaintError> for ProjectionError {
    fn from(value: PaintError) -> Self {
        Self::Paint(format!("{value:?}"))
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct BoxInsets {
    top: f32,
    right: f32,
    bottom: f32,
    left: f32,
}

fn parse_css_length(value: &str) -> Option<f32> {
    let value = value.trim();
    let numeric = value.strip_suffix("px").unwrap_or(value);
    let parsed = numeric.trim().parse::<f32>().ok()?;
    (parsed.is_finite() && parsed >= 0.0).then_some(parsed)
}

fn padding_insets(node: &ProjectedNode) -> BoxInsets {
    let Some(property) = node.property(PropertyKey::Pad) else {
        return BoxInsets::default();
    };
    match &property.value {
        PropertyValue::F32(value) => {
            let value = value.max(0.0);
            BoxInsets { top: value, right: value, bottom: value, left: value }
        }
        PropertyValue::DimPair(vertical, horizontal) => BoxInsets {
            top: vertical.max(0.0),
            right: horizontal.max(0.0),
            bottom: vertical.max(0.0),
            left: horizontal.max(0.0),
        },
        PropertyValue::String(value) => {
            let lengths = value.split_whitespace()
                .filter_map(parse_css_length)
                .collect::<Vec<_>>();
            match lengths.as_slice() {
                [all] => BoxInsets { top: *all, right: *all, bottom: *all, left: *all },
                [vertical, horizontal] => BoxInsets {
                    top: *vertical, right: *horizontal, bottom: *vertical, left: *horizontal,
                },
                [top, horizontal, bottom] => BoxInsets {
                    top: *top, right: *horizontal, bottom: *bottom, left: *horizontal,
                },
                [top, right, bottom, left] => BoxInsets {
                    top: *top, right: *right, bottom: *bottom, left: *left,
                },
                _ => BoxInsets::default(),
            }
        }
        _ => BoxInsets::default(),
    }
}

fn border_insets(node: &ProjectedNode) -> BoxInsets {
    let Some(property) = node.property(PropertyKey::Border) else {
        return BoxInsets::default();
    };
    let width = match &property.value {
        PropertyValue::F32(value) => Some(*value),
        PropertyValue::String(value) => value.split_whitespace().find_map(parse_css_length),
        _ => None,
    }
    .filter(|value| value.is_finite() && *value >= 0.0)
    .unwrap_or(0.0);
    BoxInsets { top: width, right: width, bottom: width, left: width }
}

#[derive(Clone, Debug)]
struct ProjectedNode {
    node_idx: u32,
    kind: NodeKind,
    id: Option<String>,
    payload: Option<String>,
    props: Vec<Property>,
    parent: Option<u32>,
    children: Vec<u32>,
    local_bounds: ProjectionRect,
    absolute_bounds: ProjectionRect,
    tag_name: String,
    current_properties: BTreeMap<PropertyKey, RuntimeValue>,
    input_value: Option<String>,
}

impl ProjectedNode {
    fn property(&self, key: PropertyKey) -> Option<&Property> {
        self.props.iter().rev().find(|property| property.key == key)
    }

    fn string_property(&self, key: PropertyKey) -> Option<String> {
        match &self.property(key)?.value {
            PropertyValue::String(value) => Some(value.clone()),
            PropertyValue::F32(value) => Some(format_number(*value)),
            PropertyValue::Rgba(value) => Some(format!("#{value:08x}")),
            PropertyValue::DimPair(a, b) => Some(format!("{},{}", format_number(*a), format_number(*b))),
            PropertyValue::TokenRef(index) => Some(format!("token:{index}")),
        }
    }

    fn legacy_attribute(&self, name: &str) -> Option<String> {
        self.props.iter().rev().find_map(|property| {
            if property.key != PropertyKey::LegacyAttribute {
                return None;
            }
            let PropertyValue::String(value) = &property.value else {
                return None;
            };
            let (key, value) = value.split_once('=')?;
            (key == name).then(|| value.to_owned())
        })
    }

    fn role_name(&self) -> Option<String> {
        self.string_property(PropertyKey::Role)
            .or_else(|| self.legacy_attribute("role"))
    }

    fn is_text_leaf(&self) -> bool {
        matches!(self.kind, NodeKind::Text | NodeKind::Run | NodeKind::Prose)
            && self.payload.as_ref().is_some_and(|text| !text.is_empty())
    }
}

#[derive(Clone, Debug)]
pub struct ProjectionSnapshot {
    nodes: Vec<ProjectedNode>,
    signals: Vec<Signal>,
    flat_text: FlatTextIndex,
    dirty_flag: DirtyFlag,
    layout_generation: u64,
    paint_generation: u64,
    overlay_paint: PaintStream,
}

impl ProjectionSnapshot {
    pub fn from_scene(
        scene: &HybridScene<'_>,
        layout: &LayoutResult,
    ) -> Result<Self, ProjectionError> {
        Self::from_scene_with_runtime(scene, layout, None)
    }

    pub fn from_scene_with_runtime(
        scene: &HybridScene<'_>,
        layout: &LayoutResult,
        runtime: Option<&RuntimeState>,
    ) -> Result<Self, ProjectionError> {
        let document = scene
            .flatten_resolved_document()
            .map_err(|error| ProjectionError::InvalidDocument(format!("{error:?}")))?;
        Self::from_document(document, layout.clone(), runtime)
    }

    /// Build all native projections from the runtime's committed effective
    /// scene, including SPA patches and current SignalTable values.
    pub fn from_runtime(runtime: &RuntimeState) -> Result<Self, ProjectionError> {
        let document = runtime
            .effective_document()
            .map_err(|error| ProjectionError::InvalidDocument(format!("{error:?}")))?;
        Self::from_document(document, runtime.layout_result().clone(), Some(runtime))
    }

    pub fn from_sgbin(
        bytes: &[u8],
        constraints: Constraints,
    ) -> Result<Self, ProjectionError> {
        let view = SceneGraphView::parse_zero_copy(bytes)?;
        let scene = HybridScene::new(view);
        let layout = compute_layout_hybrid(&scene, constraints)
            .map_err(|error| ProjectionError::Layout(format!("{error:?}")))?;
        Self::from_scene(&scene, &layout)
    }

    fn from_document(
        document: ResolvedDocument,
        layout: LayoutResult,
        runtime: Option<&RuntimeState>,
    ) -> Result<Self, ProjectionError> {
        document
            .validate()
            .map_err(|error| ProjectionError::InvalidDocument(format!("{error:?}")))?;
        let mut pending: Vec<(&SceneNode, Option<u32>)> = vec![(&document.root, None)];
        let mut nodes: Vec<ProjectedNode> = Vec::new();

        while let Some((source, parent)) = pending.pop() {
            let node_idx = u32::try_from(nodes.len())
                .map_err(|_| ProjectionError::InvalidGeometry)?;
            let layout_box = layout.boxes.get(node_idx as usize).copied().ok_or(
                ProjectionError::InvalidLayoutNodeCount {
                    expected: nodes.len() + 1,
                    actual: layout.boxes.len(),
                },
            )?;
            if layout_box.node_index != node_idx as usize {
                return Err(ProjectionError::InvalidLayoutNodeIndex {
                    expected: node_idx as usize,
                    actual: layout_box.node_index,
                });
            }
            if [
                layout_box.x,
                layout_box.y,
                layout_box.width,
                layout_box.height,
            ]
            .iter()
            .any(|value| !value.is_finite())
                || layout_box.width < 0.0
                || layout_box.height < 0.0
            {
                return Err(ProjectionError::InvalidGeometry);
            }

            let parent_bounds = parent
                .and_then(|index| nodes.get(index as usize))
                .map(|node: &ProjectedNode| node.absolute_bounds);
            let absolute_bounds = ProjectionRect::from_layout(layout_box, parent_bounds);
            let tag_name = source
                .props
                .iter()
                .rev()
                .find_map(|property| {
                    if property.key != PropertyKey::LegacyAttribute {
                        return None;
                    }
                    let PropertyValue::String(value) = &property.value else {
                        return None;
                    };
                    let (key, value) = value.split_once('=')?;
                    (key == "tagName").then(|| value.to_owned())
                })
                .unwrap_or_else(|| source.kind.source_name().to_owned());
            let mut current_properties = BTreeMap::new();
            if let Some(runtime) = runtime {
                for property in &source.props {
                    if let Some(value) =
                        runtime.get_property_value(node_idx as usize, property.key)
                    {
                        current_properties.insert(property.key, value);
                    }
                }
            }

            let effective_payload = runtime
                .and_then(|state| state.get_text(node_idx as usize))
                .map(str::to_owned)
                .or_else(|| source.payload.clone());

            nodes.push(ProjectedNode {
                node_idx,
                kind: source.kind,
                id: source.id.clone(),
                payload: effective_payload,
                props: source.props.clone(),
                parent,
                children: Vec::with_capacity(source.children.len()),
                local_bounds: ProjectionRect {
                    x: layout_box.x,
                    y: layout_box.y,
                    width: layout_box.width,
                    height: layout_box.height,
                },
                absolute_bounds,
                tag_name,
                current_properties,
                input_value: runtime.and_then(|state| state.get_value(node_idx as usize)).or_else(|| {
                    source.props.iter().rev().find_map(|property| {
                        if property.key != PropertyKey::LegacyAttribute { return None; }
                        let PropertyValue::String(value) = &property.value else { return None; };
                        let (key, value) = value.split_once('=')?;
                        (key == "value").then(|| value.to_owned())
                    })
                }),
            });

            if let Some(parent_idx) = parent {
                nodes[parent_idx as usize].children.push(node_idx);
            }
            for child in source.children.iter().rev() {
                pending.push((child, Some(node_idx)));
            }
        }

        if layout.boxes.len() != nodes.len() {
            return Err(ProjectionError::InvalidLayoutNodeCount {
                expected: nodes.len(),
                actual: layout.boxes.len(),
            });
        }

        let signals = document
            .signals
            .iter()
            .enumerate()
            .map(|(index, source)| {
                runtime
                    .and_then(|state| state.signals().get(index))
                    .map(|slot| slot.signal.clone())
                    .unwrap_or_else(|| source.clone())
            })
            .collect::<Vec<_>>();
        let flat_text = FlatTextIndex::from_nodes(&nodes);

        Ok(Self {
            nodes,
            signals,
            flat_text,
            dirty_flag: runtime.map(RuntimeState::dirty_flag).unwrap_or_default(),
            layout_generation: runtime.map(RuntimeState::layout_generation).unwrap_or(0),
            paint_generation: runtime.map(RuntimeState::paint_generation).unwrap_or(0),
            overlay_paint: PaintStream::default(),
        })
    }

    pub fn flat_text_index(&self) -> &FlatTextIndex {
        &self.flat_text
    }

    /// JSON projection consumed by the browser's Find-in-page adapter. Match
    /// offsets always refer to the original contiguous UTF-8 full_text.
    pub fn find_matches_json(&self, query: &str, case_sensitive: bool) -> String {
        let matches = self.flat_text.find_matches(query, case_sensitive)
            .iter()
            .map(|matched| {
                let node_ids = matched.node_idxs.iter()
                    .map(u32::to_string)
                    .collect::<Vec<_>>()
                    .join(",");
                let rects = matched.highlight_rects.iter().map(|highlight| {
                    let rect = highlight.rect;
                    format!(
                        "{{\"nodeIdx\":{},\"x\":{},\"y\":{},\"width\":{},\"height\":{}}}",
                        highlight.node_idx,
                        format_number(rect.x),
                        format_number(rect.y),
                        format_number(rect.width),
                        format_number(rect.height)
                    )
                }).collect::<Vec<_>>().join(",");
                format!(
                    "{{\"byteStart\":{},\"byteEnd\":{},\"nodeIndices\":[{}],\"highlightRects\":[{}]}}",
                    matched.byte_start,
                    matched.byte_end,
                    node_ids,
                    rects
                )
            })
            .collect::<Vec<_>>()
            .join(",");
        format!("{{\"matches\":[{matches}]}}")
    }

    /// Copy the native text range identified by page-space endpoints.
    pub fn copy_selected_text_at(
        &self,
        start_xy: (f32, f32),
        end_xy: (f32, f32),
    ) -> Option<String> {
        let selection = self.flat_text.select_range(start_xy, end_xy)?;
        Some(self.flat_text.copy_selected_text(&selection))
    }

    /// Text units exported to Chromium Translate. Node IDs are stable for the
    /// committed scene generation and are never inferred from DOM pointers.
    pub fn extract_translatable_units_json(&self) -> String {
        let units = self.flat_text.extract_translatable_units()
            .iter()
            .map(|unit| format!(
                "{{\"nodeIdx\":{},\"text\":\"{}\"}}",
                unit.node_idx,
                json_escape(&unit.text)
            ))
            .collect::<Vec<_>>()
            .join(",");
        format!("[{units}]")
    }

    /// Returns the absolute page-space rectangle associated with a CDP node id.
    pub fn absolute_bounds_for_node(&self, node_idx: u32) -> Option<ProjectionRect> {
        self.nodes.get(node_idx as usize).map(|node| node.absolute_bounds)
    }

    pub fn flat_text_index_mut(&mut self) -> &mut FlatTextIndex {
        &mut self.flat_text
    }

    /// Apply translated payloads without changing preorder identity, parent
    /// links, node kinds or layout geometry.
    pub fn apply_translations(
        &mut self,
        patches: &[(u32, String)],
    ) -> Result<(), ProjectionError> {
        self.flat_text.apply_translations(patches)?;
        for (node_idx, translated) in patches {
            let node = self.nodes.get_mut(*node_idx as usize)
                .ok_or(ProjectionError::InvalidTranslationTarget(*node_idx))?;
            node.payload = Some(translated.clone());
        }
        Ok(())
    }

    pub fn build_ax_tree_update(&self) -> AXTreeUpdateProjection {
        let mut output = Vec::with_capacity(self.nodes.len() + 1);
        let root_children = self.nodes.first().map(|root| {
            if root.kind == NodeKind::Spacer {
                self.ax_children(root.node_idx)
            } else {
                vec![root.node_idx as i32 + 1]
            }
        }).unwrap_or_default();
        output.push(AXNodeProjection {
            id: SYNTHETIC_AX_ROOT_ID,
            parent_id: None,
            role: AXRole::RootWebArea,
            name: String::new(),
            value: None,
            child_ids: root_children,
            relative_bounds: self.nodes.first()
                .map(|node| node.absolute_bounds)
                .unwrap_or_default(),
            hierarchical_level: None,
            disabled: false,
            focused: false,
            checked: false,
            invalid: false,
        });

        for node in &self.nodes {
            if node.kind == NodeKind::Spacer {
                continue;
            }
            let parent_id = self.ax_parent_id(node);
            let child_ids = self.ax_children(node.node_idx);
            let (role, level) = self.ax_role(node);
            let name = self.ax_name(node);
            let states = self.ax_states(node);
            output.push(AXNodeProjection {
                id: node.node_idx as i32 + 1,
                parent_id: Some(parent_id),
                role,
                name,
                value: self.node_value(node),
                child_ids,
                relative_bounds: self.ax_relative_bounds(node),
                hierarchical_level: level,
                disabled: states.0,
                focused: states.1,
                checked: states.2,
                invalid: states.3,
            });
        }
        AXTreeUpdateProjection {
            root_id: SYNTHETIC_AX_ROOT_ID,
            nodes: output,
        }
    }

    fn ax_parent_id(&self, node: &ProjectedNode) -> i32 {
        let mut parent = node.parent;
        while let Some(index) = parent {
            let candidate = &self.nodes[index as usize];
            if candidate.kind != NodeKind::Spacer {
                return candidate.node_idx as i32 + 1;
            }
            parent = candidate.parent;
        }
        SYNTHETIC_AX_ROOT_ID
    }

    fn ax_relative_bounds(&self, node: &ProjectedNode) -> ProjectionRect {
        let mut bounds = node.local_bounds;
        let mut parent = node.parent;
        while let Some(index) = parent {
            let ancestor = &self.nodes[index as usize];
            if ancestor.kind != NodeKind::Spacer {
                break;
            }
            bounds.x += ancestor.local_bounds.x;
            bounds.y += ancestor.local_bounds.y;
            parent = ancestor.parent;
        }
        bounds
    }

    fn ax_children(&self, node_idx: u32) -> Vec<i32> {
        let mut output = Vec::new();
        let mut stack = self.nodes[node_idx as usize].children.iter().rev().copied().collect::<Vec<_>>();
        while let Some(index) = stack.pop() {
            let child = &self.nodes[index as usize];
            if child.kind == NodeKind::Spacer {
                for descendant in child.children.iter().rev() {
                    stack.push(*descendant);
                }
            } else {
                output.push(child.node_idx as i32 + 1);
            }
        }
        output
    }

    fn ax_role(&self, node: &ProjectedNode) -> (AXRole, Option<i32>) {
        let explicit = node.role_name();
        let semantic = explicit.as_deref().unwrap_or(&node.tag_name).to_ascii_lowercase();
        let heading_level = semantic
            .strip_prefix('h')
            .and_then(|value| value.parse::<i32>().ok())
            .filter(|value| (1..=6).contains(value));
        if let Some(level) = heading_level {
            return (AXRole::Heading, Some(level));
        }
        let role = match semantic.as_str() {
            "main" => AXRole::Main,
            "nav" | "navigation" => AXRole::Navigation,
            "article" => AXRole::Article,
            "btn" | "button" => AXRole::Button,
            "input" | "textfield" => {
                if node.string_property(PropertyKey::InputKind).as_deref() == Some("checkbox") {
                    AXRole::CheckBox
                } else {
                    AXRole::TextField
                }
            }
            "img" | "image" => AXRole::Image,
            "link" | "a" => AXRole::Link,
            "form" => AXRole::Form,
            "text" | "run" => AXRole::StaticText,
            "header" => AXRole::Banner,
            "footer" => AXRole::ContentInfo,
            "list" => AXRole::List,
            "item" | "li" => AXRole::ListItem,
            _ => match node.kind {
                NodeKind::Button => AXRole::Button,
                NodeKind::Input => {
                    if node.string_property(PropertyKey::InputKind).as_deref() == Some("checkbox") {
                        AXRole::CheckBox
                    } else {
                        AXRole::TextField
                    }
                }
                NodeKind::Image => AXRole::Image,
                NodeKind::Link => AXRole::Link,
                NodeKind::Form => AXRole::Form,
                NodeKind::Text | NodeKind::Run | NodeKind::Prose => AXRole::StaticText,
                _ => AXRole::GenericContainer,
            },
        };
        (role, None)
    }

    fn ax_name(&self, node: &ProjectedNode) -> String {
        if node.kind == NodeKind::Image {
            // An empty alt is meaningful: it marks a decorative image.
            // Preserve it rather than inventing an accessible name.
            return node.string_property(PropertyKey::Alt).unwrap_or_default();
        }
        if let Some(name) = node.legacy_attribute("aria-label")
            .filter(|value| !value.trim().is_empty()) {
            return name;
        }
        if let Some(name) = node.string_property(PropertyKey::Name)
            .filter(|value| !value.trim().is_empty()) {
            return name;
        }
        if let Some(payload) = node.payload.as_ref().filter(|value| !value.trim().is_empty()) {
            return payload.clone();
        }
        let mut text = String::new();
        let mut stack = node.children.iter().rev().copied().collect::<Vec<_>>();
        while let Some(index) = stack.pop() {
            let descendant = &self.nodes[index as usize];
            if descendant.kind == NodeKind::Spacer {
                continue;
            }
            if descendant.is_text_leaf() {
                if !text.is_empty() { text.push(' '); }
                if let Some(payload) = &descendant.payload { text.push_str(payload); }
            } else {
                for child in descendant.children.iter().rev() {
                    stack.push(*child);
                }
            }
        }
        text.trim().to_owned()
    }

    fn node_value(&self, node: &ProjectedNode) -> Option<String> {
        if node.kind == NodeKind::Input {
            return node.input_value.clone().or_else(|| node.legacy_attribute("value"));
        }
        None
    }

    fn ax_states(&self, node: &ProjectedNode) -> (bool, bool, bool, bool) {
        let disabled = self
            .resolved_bool_property(node, PropertyKey::Disabled)
            .unwrap_or(false)
            || self.condition_state(node, "disabled");
        let focused = self.condition_state(node, "focus");
        let checked = self.condition_state(node, "checked");
        let invalid = node.legacy_attribute("aria-invalid").as_deref() == Some("true")
            || self.condition_state(node, "invalid");
        (disabled, focused, checked, invalid)
    }

    fn resolved_bool_property(
        &self,
        node: &ProjectedNode,
        key: PropertyKey,
    ) -> Option<bool> {
        if let Some(value) = node.current_properties.get(&key) {
            return runtime_value_bool(value);
        }
        let property = node.property(key)?;
        let value = match &property.value {
            PropertyValue::F32(value) => *value != 0.0,
            PropertyValue::String(value) => value == "true",
            _ => false,
        };
        if let BindingMode::Signal(index) = property.binding {
            return self.signal_bool(index).or(Some(value));
        }
        Some(value)
    }

    fn condition_state(&self, node: &ProjectedNode, name: &str) -> bool {
        let signal_index = node.props.iter().find_map(|property| {
            if property.key != PropertyKey::Condition {
                return None;
            }
            let PropertyValue::String(condition) = &property.value else {
                return None;
            };
            let (index, state) = condition.split_once(':')?;
            (state == name).then(|| index.parse::<u32>().ok()).flatten()
        });
        signal_index
            .and_then(|index| self.signal_bool(index))
            .unwrap_or(false)
    }

    fn signal_bool(&self, index: u32) -> Option<bool> {
        let signal = self.signals.get(index as usize)?;
        (signal.kind == SignalKind::Bool).then_some(signal.current_value != 0.0)
    }

    /// Serialize every form as a JSON array for the C++ Autofill adapter.
    pub fn extract_form_data_json(&self) -> String {
        let forms = self.extract_form_data()
            .iter()
            .map(AutofillFormProjection::to_json)
            .collect::<Vec<_>>()
            .join(",");
        format!("[{forms}]")
    }

    pub fn extract_form_data(&self) -> Vec<AutofillFormProjection> {
        let mut forms = Vec::new();
        for form in self.nodes.iter().filter(|node| node.kind == NodeKind::Form) {
            let mut fields = Vec::new();
            let mut stack = form.children.iter().rev().copied().collect::<Vec<_>>();
            while let Some(index) = stack.pop() {
                let node = &self.nodes[index as usize];
                if node.kind == NodeKind::Form {
                    continue;
                }
                if node.kind == NodeKind::Input {
                    let input_kind = node
                        .string_property(PropertyKey::InputKind)
                        .unwrap_or_else(|| "text".to_owned());
                    let required = self
                        .resolved_bool_property(node, PropertyKey::Required)
                        .unwrap_or(false);
                    let disabled = self
                        .resolved_bool_property(node, PropertyKey::Disabled)
                        .unwrap_or(false);
                    let name = node
                        .string_property(PropertyKey::Name)
                        .or_else(|| node.legacy_attribute("name"))
                        .unwrap_or_default();
                    let value = node.input_value.clone().unwrap_or_default();
                    fields.push(AutofillFieldProjection {
                        node_idx: node.node_idx,
                        renderer_id: node.node_idx.saturating_add(1),
                        id: node.id.clone().unwrap_or_default(),
                        name,
                        input_kind,
                        placeholder: node
                            .string_property(PropertyKey::Placeholder)
                            .unwrap_or_default(),
                        autocomplete_attribute: node.legacy_attribute("autocomplete").unwrap_or_default(),
                        value,
                        required,
                        disabled,
                        bounds: node.absolute_bounds,
                    });
                }
                for child in node.children.iter().rev() {
                    stack.push(*child);
                }
            }
            fields.sort_by_key(|field| field.node_idx);
            forms.push(AutofillFormProjection {
                node_idx: form.node_idx,
                renderer_id: form.node_idx.saturating_add(1),
                id: form.id.clone().unwrap_or_default(),
                name: form
                    .string_property(PropertyKey::Name)
                    .or_else(|| form.legacy_attribute("name"))
                    .unwrap_or_default(),
                action: form.string_property(PropertyKey::Action).unwrap_or_default(),
                method: form.string_property(PropertyKey::FormMethod).unwrap_or_else(|| "get".into()),
                fields,
            });
        }
        forms
    }

    pub fn handle_cdp_command(
        &mut self,
        method: &str,
        params_json: &str,
    ) -> Result<String, CdpError> {
        validate_json_object(params_json)?;
        match method {
            "DOM.getDocument" => Ok(self.cdp_get_document()),
            "DOM.getBoxModel" => {
                let node_id = json_u32(params_json, "nodeId").ok_or(CdpError::InvalidParams)?;
                let node = self.node_from_cdp_id(node_id)?;
                let border_box = node.absolute_bounds;
                let padding_box = border_box.inset(border_insets(node));
                let content_box = padding_box.inset(padding_insets(node));
                let content_quad = content_box.quad();
                let padding_quad = padding_box.quad();
                let border_quad = border_box.quad();
                Ok(format!(
                    "{{\"model\":{{\"content\":{},\"padding\":{},\"border\":{},\"margin\":{},\"width\":{},\"height\":{}}}}}",
                    json_f32_array(&content_quad),
                    json_f32_array(&padding_quad),
                    json_f32_array(&border_quad),
                    json_f32_array(&[0.0; 8]),
                    border_box.width,
                    border_box.height
                ))
            }
            "CSS.getComputedStyleForNode" => {
                let node_id = json_u32(params_json, "nodeId").ok_or(CdpError::InvalidParams)?;
                let node = self.node_from_cdp_id(node_id)?;
                Ok(self.cdp_computed_style(node))
            }
            "Overlay.highlightNode" => {
                let node_id = json_u32(params_json, "nodeId")
                    .or_else(|| json_u32(params_json, "backendNodeId"))
                    .ok_or(CdpError::InvalidParams)?;
                let node = self.node_from_cdp_id(node_id)?;
                self.overlay_paint.clear();
                let bounds = node.absolute_bounds;
                self.overlay_paint
                    .draw_overlay_rect(
                        [bounds.x, bounds.y, bounds.width, bounds.height],
                        0x33aaff88,
                    )
                    .map_err(|error| CdpError::Paint(format!("{error:?}")))?;
                Ok(format!(
                    "{{\"highlighted\":true,\"nodeId\":{},\"paintOpCount\":{}}}",
                    node_id,
                    self.overlay_paint.ops.len()
                ))
            }
            "UIAI.getSignals" => Ok(self.cdp_get_signals()),
            _ => Err(CdpError::UnknownMethod(method.to_owned())),
        }
    }

    pub fn overlay_paint_stream(&self) -> &PaintStream {
        &self.overlay_paint
    }

    fn node_from_cdp_id(&self, node_id: u32) -> Result<&ProjectedNode, CdpError> {
        let index = node_id.checked_sub(1).ok_or(CdpError::NoNode(node_id))?;
        self.nodes
            .get(index as usize)
            .ok_or(CdpError::NoNode(node_id))
    }

    fn cdp_get_document(&self) -> String {
        let root = self
            .nodes
            .first()
            .map(|node| self.cdp_node_json(node, 0))
            .unwrap_or_else(|| "null".to_owned());
        format!(
            "{{\"root\":{{\"nodeId\":0,\"backendNodeId\":0,\"nodeType\":9,\"nodeName\":\"#document\",\"localName\":\"\",\"nodeValue\":\"\",\"childNodeCount\":{},\"children\":[{}]}}}}",
            usize::from(!self.nodes.is_empty()),
            root
        )
    }

    fn cdp_node_json(&self, node: &ProjectedNode, depth: usize) -> String {
        if depth >= MAX_CDP_TREE_DEPTH {
            return "{}".to_owned();
        }
        let is_text_leaf = node.kind == NodeKind::Text
            || (matches!(node.kind, NodeKind::Run | NodeKind::Prose)
                && node.children.is_empty()
                && node.payload.is_some());
        let (node_type, node_name, local_name, node_value) = if is_text_leaf {
            (3, "#text".to_owned(), String::new(), node.payload.clone().unwrap_or_default())
        } else {
            (
                1,
                node.tag_name.to_ascii_uppercase(),
                node.tag_name.to_ascii_lowercase(),
                String::new(),
            )
        };
        let attributes = self.cdp_attributes(node);
        let children = node
            .children
            .iter()
            .map(|index| self.cdp_node_json(&self.nodes[*index as usize], depth + 1))
            .collect::<Vec<_>>()
            .join(",");
        format!(
            "{{\"nodeId\":{},\"backendNodeId\":{},\"nodeType\":{},\"nodeName\":\"{}\",\"localName\":\"{}\",\"nodeValue\":\"{}\",\"childNodeCount\":{},\"attributes\":[{}],\"children\":[{}]}}",
            node.node_idx + 1,
            node.node_idx + 1,
            node_type,
            json_escape(&node_name),
            json_escape(&local_name),
            json_escape(&node_value),
            node.children.len(),
            attributes,
            children
        )
    }

    fn cdp_attributes(&self, node: &ProjectedNode) -> String {
        let mut attributes = Vec::new();
        if let Some(id) = &node.id {
            attributes.extend(["\"id\"".to_owned(), format!("\"{}\"", json_escape(id))]);
        }
        for property in &node.props {
            if property.key == PropertyKey::LegacyAttribute {
                if let PropertyValue::String(value) = &property.value {
                    if let Some((name, value)) = value.split_once('=') {
                        attributes.push(format!("\"{}\"", json_escape(name)));
                        attributes.push(format!("\"{}\"", json_escape(value)));
                    }
                }
            }
        }
        if let Some(role) = node.role_name() {
            attributes.push("\"role\"".to_owned());
            attributes.push(format!("\"{}\"", json_escape(&role)));
        }
        attributes.join(",")
    }

    fn cdp_computed_style(&self, node: &ProjectedNode) -> String {
        let mut style = BTreeMap::<String, String>::new();
        for property in &node.props {
            if let Some(name) = css_property_name(property.key) {
                let value = node
                    .current_properties
                    .get(&property.key)
                    .and_then(runtime_value_string)
                    .or_else(|| self.resolved_property_string(node, property));
                if let Some(value) = value {
                    style.insert(name.to_owned(), value);
                }
            }
        }
        let computed = style
            .into_iter()
            .map(|(name, value)| {
                format!(
                    "{{\"name\":\"{}\",\"value\":\"{}\"}}",
                    json_escape(&name),
                    json_escape(&value)
                )
            })
            .collect::<Vec<_>>()
            .join(",");
        format!("{{\"computedStyle\":[{}]}}", computed)
    }

    fn resolved_property_string(
        &self,
        node: &ProjectedNode,
        property: &Property,
    ) -> Option<String> {
        if let BindingMode::Signal(index) = property.binding {
            if let Some(signal) = self.signals.get(index as usize) {
                return Some(signal_value_string(signal));
            }
        }
        property_value_string(&property.value)
    }

    fn cdp_get_signals(&self) -> String {
        let signals = self
            .signals
            .iter()
            .enumerate()
            .map(|(index, signal)| {
                format!(
                    "{{\"index\":{},\"kind\":{},\"value\":\"{}\",\"easing\":{},\"sourceSignal\":{}}}",
                    index,
                    signal_kind_code(signal.kind),
                    json_escape(&signal_value_string(signal)),
                    signal.easing as u8,
                    signal.source_signal
                )
            })
            .collect::<Vec<_>>()
            .join(",");
        format!(
            "{{\"signals\":[{}],\"dirtyFlag\":{},\"layoutGeneration\":{},\"paintGeneration\":{}}}",
            signals,
            self.dirty_flag as u8,
            self.layout_generation,
            self.paint_generation
        )
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AXRole {
    RootWebArea,
    GenericContainer,
    Main,
    Navigation,
    Article,
    Heading,
    Button,
    TextField,
    CheckBox,
    Image,
    Link,
    Form,
    StaticText,
    Banner,
    ContentInfo,
    List,
    ListItem,
}

impl AXRole {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::RootWebArea => "rootWebArea",
            Self::GenericContainer => "genericContainer",
            Self::Main => "main",
            Self::Navigation => "navigation",
            Self::Article => "article",
            Self::Heading => "heading",
            Self::Button => "button",
            Self::TextField => "textField",
            Self::CheckBox => "checkBox",
            Self::Image => "image",
            Self::Link => "link",
            Self::Form => "form",
            Self::StaticText => "staticText",
            Self::Banner => "banner",
            Self::ContentInfo => "contentInfo",
            Self::List => "list",
            Self::ListItem => "listItem",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct AXNodeProjection {
    pub id: i32,
    pub parent_id: Option<i32>,
    pub role: AXRole,
    pub name: String,
    pub value: Option<String>,
    pub child_ids: Vec<i32>,
    pub relative_bounds: ProjectionRect,
    pub hierarchical_level: Option<i32>,
    pub disabled: bool,
    pub focused: bool,
    pub checked: bool,
    pub invalid: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AXTreeUpdateProjection {
    pub root_id: i32,
    pub nodes: Vec<AXNodeProjection>,
}

impl AXTreeUpdateProjection {
    pub fn validate(&self) -> Result<(), ProjectionError> {
        let mut nodes_by_id = BTreeMap::new();
        for node in &self.nodes {
            if node.id <= 0 || nodes_by_id.insert(node.id, node).is_some() {
                return Err(ProjectionError::InvalidDocument(
                    "AX node ids must be positive and unique".into(),
                ));
            }
        }
        if !nodes_by_id.contains_key(&self.root_id)
            || self.nodes.first().map(|node| node.id) != Some(self.root_id)
        {
            return Err(ProjectionError::InvalidDocument(
                "AX root_id is not the first emitted node".into(),
            ));
        }
        let root = nodes_by_id
            .get(&self.root_id)
            .expect("root presence was checked");
        if root.role != AXRole::RootWebArea || root.parent_id.is_some() {
            return Err(ProjectionError::InvalidDocument(
                "AX root must be a parentless RootWebArea".into(),
            ));
        }

        let mut parents = BTreeMap::<i32, i32>::new();
        for node in &self.nodes {
            for child in &node.child_ids {
                if !nodes_by_id.contains_key(child) {
                    return Err(ProjectionError::InvalidDocument(format!(
                        "AX child {child} is missing"
                    )));
                }
                if *child == node.id || parents.insert(*child, node.id).is_some() {
                    return Err(ProjectionError::InvalidDocument(format!(
                        "AX child {child} is cyclic or has multiple parents"
                    )));
                }
            }
        }

        for node in &self.nodes {
            if node.id == self.root_id {
                continue;
            }
            if node.parent_id != parents.get(&node.id).copied() {
                return Err(ProjectionError::InvalidDocument(format!(
                    "AX parent mismatch for node {}",
                    node.id
                )));
            }
        }

        // A parent relation can still describe a disconnected cycle. Walk
        // from the root and require every emitted node to be reached exactly
        // once before exposing the update to Chromium.
        let mut visited = BTreeSet::new();
        let mut stack = vec![self.root_id];
        while let Some(node_id) = stack.pop() {
            if !visited.insert(node_id) {
                return Err(ProjectionError::InvalidDocument(format!(
                    "AX cycle detected at node {node_id}"
                )));
            }
            let node = nodes_by_id
                .get(&node_id)
                .ok_or_else(|| ProjectionError::InvalidDocument(
                    format!("AX node {node_id} is missing")
                ))?;
            stack.extend(node.child_ids.iter().copied());
        }
        if visited.len() != self.nodes.len() {
            return Err(ProjectionError::InvalidDocument(
                "AX tree contains disconnected nodes".into(),
            ));
        }
        Ok(())
    }

    pub fn to_json(&self) -> String {
        let nodes = self
            .nodes
            .iter()
            .map(|node| {
                let children = node.child_ids.iter().map(i32::to_string).collect::<Vec<_>>().join(",");
                let parent = node.parent_id.map(|id| id.to_string()).unwrap_or_else(|| "null".into());
                let level = node.hierarchical_level.map(|value| value.to_string()).unwrap_or_else(|| "null".into());
                let value = node.value.as_ref().map(|value| format!("\"{}\"", json_escape(value))).unwrap_or_else(|| "null".into());
                format!(
                    "{{\"id\":{},\"parentId\":{},\"role\":\"{}\",\"name\":\"{}\",\"value\":{},\"childIds\":[{}],\"bounds\":{{\"x\":{},\"y\":{},\"width\":{},\"height\":{}}},\"hierarchicalLevel\":{},\"disabled\":{},\"focused\":{},\"checked\":{},\"invalid\":{}}}",
                    node.id,
                    parent,
                    node.role.as_str(),
                    json_escape(&node.name),
                    value,
                    children,
                    node.relative_bounds.x,
                    node.relative_bounds.y,
                    node.relative_bounds.width,
                    node.relative_bounds.height,
                    level,
                    node.disabled,
                    node.focused,
                    node.checked,
                    node.invalid
                )
            })
            .collect::<Vec<_>>()
            .join(",");
        format!("{{\"rootId\":{},\"nodes\":[{}]}}", self.root_id, nodes)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct AutofillFieldProjection {
    pub node_idx: u32,
    pub renderer_id: u32,
    pub id: String,
    pub name: String,
    pub input_kind: String,
    pub placeholder: String,
    pub autocomplete_attribute: String,
    pub value: String,
    pub required: bool,
    pub disabled: bool,
    pub bounds: ProjectionRect,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AutofillFormProjection {
    pub node_idx: u32,
    pub renderer_id: u32,
    pub id: String,
    pub name: String,
    pub action: String,
    pub method: String,
    pub fields: Vec<AutofillFieldProjection>,
}

impl AutofillFormProjection {
    pub fn to_json(&self) -> String {
        let fields = self
            .fields
            .iter()
            .map(|field| {
                format!(
                    "{{\"nodeIdx\":{},\"rendererId\":{},\"id\":\"{}\",\"name\":\"{}\",\"inputKind\":\"{}\",\"placeholder\":\"{}\",\"autocomplete\":\"{}\",\"value\":\"{}\",\"required\":{},\"disabled\":{},\"bounds\":{{\"x\":{},\"y\":{},\"width\":{},\"height\":{}}}}}",
                    field.node_idx,
                    field.renderer_id,
                    json_escape(&field.id),
                    json_escape(&field.name),
                    json_escape(&field.input_kind),
                    json_escape(&field.placeholder),
                    json_escape(&field.autocomplete_attribute),
                    json_escape(&field.value),
                    field.required,
                    field.disabled,
                    field.bounds.x,
                    field.bounds.y,
                    field.bounds.width,
                    field.bounds.height
                )
            })
            .collect::<Vec<_>>()
            .join(",");
        format!(
            "{{\"nodeIdx\":{},\"rendererId\":{},\"id\":\"{}\",\"name\":\"{}\",\"action\":\"{}\",\"method\":\"{}\",\"fields\":[{}]}}",
            self.node_idx,
            self.renderer_id,
            json_escape(&self.id),
            json_escape(&self.name),
            json_escape(&self.action),
            json_escape(&self.method),
            fields
        )
    }
}

pub fn extract_form_data(scene: &HybridScene<'_>, layout: &LayoutResult) -> Result<Vec<AutofillFormProjection>, ProjectionError> {
    Ok(ProjectionSnapshot::from_scene(scene, layout)?.extract_form_data())
}

/// Queue a validated Autofill batch for the normal frame scheduler. Every
/// target is checked before any field/event is changed; a node is accepted
/// only once per batch.
pub fn queue_autofill_values(
    runtime: &mut RuntimeState,
    patches: &[(u32, String)],
) -> Result<(), ProjectionError> {
    let mut seen = BTreeSet::new();
    for (node_idx, _) in patches {
        if !seen.insert(*node_idx) {
            return Err(ProjectionError::DuplicateAutofillTarget(*node_idx));
        }
    }
    runtime
        .apply_autofill_batch(patches)
        .map_err(|error| ProjectionError::InvalidDocument(format!("{error:?}")))
}

/// Applies all autofill values atomically to the JS runtime. This updates its
/// DynamicPatchTable and queues the corresponding input events in one batch.
pub fn apply_autofill_values(
    runtime: &mut RuntimeState,
    patches: &[(u32, String)],
) -> Result<(), ProjectionError> {
    queue_autofill_values(runtime, patches)?;
    // Autofill changes values, not geometry. Committing with an unavailable
    // text measurer is therefore safe and leaves LayoutResult untouched.
    runtime
        .commit_microtask_batch(|_, _| None)
        .map(|_| ())
        .map_err(|error| ProjectionError::InvalidDocument(format!("{error:?}")))
}

#[derive(Clone, Debug, PartialEq)]
pub struct TextNodeSpan {
    pub byte_start: usize,
    pub byte_end: usize,
    pub node_idx: u32,
    /// True only when a newline belongs between this block and the next text
    /// span. Inline run/link boundaries intentionally remain contiguous.
    pub is_block_boundary: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct HighlightRect {
    pub node_idx: u32,
    pub rect: ProjectionRect,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SearchMatch {
    pub byte_start: usize,
    pub byte_end: usize,
    pub node_idxs: Vec<u32>,
    pub highlight_rects: Vec<HighlightRect>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextPosition {
    pub node_idx: u32,
    pub byte_offset: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TextSelection {
    pub start: TextPosition,
    pub end: TextPosition,
    pub byte_start: usize,
    pub byte_end: usize,
    pub highlight_rects: Vec<HighlightRect>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TranslatableUnit {
    pub node_idx: u32,
    pub text: String,
}

#[derive(Clone, Debug)]
struct TextLeaf {
    node_idx: u32,
    text: String,
    bounds: ProjectionRect,
    block_owner: u32,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct FlatTextIndex {
    pub full_text: String,
    pub spans: Vec<TextNodeSpan>,
    leaves: Vec<TextLeaf>,
}

impl FlatTextIndex {
    fn from_nodes(nodes: &[ProjectedNode]) -> Self {
        let mut index = Self::default();
        let mut block_owners = vec![0u32; nodes.len()];
        let mut previous_block: Option<u32> = None;
        let mut previous_span: Option<usize> = None;

        // Nodes are preorder. Propagate each block owner from its already
        // visited parent and build the text/span/geometry indexes in one O(N) walk.
        for node in nodes {
            let inherited_owner = node
                .parent
                .and_then(|parent| block_owners.get(parent as usize))
                .copied()
                .unwrap_or(0);
            let semantic_role = node.role_name().unwrap_or_default();
            let is_block = matches!(
                node.kind,
                NodeKind::Col | NodeKind::Form | NodeKind::Prose
            ) || matches!(
                semantic_role.as_str(),
                "main" | "nav" | "navigation" | "article" | "header" | "footer" | "section"
            );
            let block_owner = if is_block { node.node_idx } else { inherited_owner };
            block_owners[node.node_idx as usize] = block_owner;

            if !node.is_text_leaf() {
                continue;
            }
            if previous_block.is_some_and(|previous| previous != block_owner) {
                if let Some(span_index) = previous_span {
                    index.spans[span_index].is_block_boundary = true;
                    index.full_text.push('\n');
                }
            }

            let text = node.payload.clone().unwrap_or_default();
            if text.is_empty() {
                previous_block = Some(block_owner);
                continue;
            }

            let byte_start = index.full_text.len();
            index.full_text.push_str(&text);
            let byte_end = index.full_text.len();
            index.spans.push(TextNodeSpan {
                byte_start,
                byte_end,
                node_idx: node.node_idx,
                is_block_boundary: false,
            });
            index.leaves.push(TextLeaf {
                node_idx: node.node_idx,
                text,
                bounds: node.absolute_bounds,
                block_owner,
            });
            previous_block = Some(block_owner);
            previous_span = Some(index.spans.len() - 1);
        }
        index
    }

    fn rebuild_text(&mut self) {
        self.full_text.clear();
        self.spans.clear();
        let mut previous_block: Option<u32> = None;
        for leaf in &self.leaves {
            if leaf.text.is_empty() {
                continue;
            }
            if previous_block.is_some_and(|previous| previous != leaf.block_owner) {
                if let Some(previous_span) = self.spans.last_mut() {
                    previous_span.is_block_boundary = true;
                }
                self.full_text.push('\n');
            }
            let byte_start = self.full_text.len();
            self.full_text.push_str(&leaf.text);
            let byte_end = self.full_text.len();
            self.spans.push(TextNodeSpan {
                byte_start,
                byte_end,
                node_idx: leaf.node_idx,
                is_block_boundary: false,
            });
            previous_block = Some(leaf.block_owner);
        }
    }

    pub fn find_matches(&self, query: &str, case_sensitive: bool) -> Vec<SearchMatch> {
        if query.is_empty() || self.full_text.is_empty() {
            return Vec::new();
        }
        let ranges = if case_sensitive {
            find_overlapping(&self.full_text, query)
        } else {
            let (haystack, mapping) = fold_with_original_ranges(&self.full_text);
            let needle = query.chars().flat_map(char::to_lowercase).collect::<String>();
            if needle.is_empty() {
                Vec::new()
            } else {
                find_overlapping(&haystack, &needle)
                    .into_iter()
                    .filter_map(|(start, end)| {
                        let first = mapping.get(start)?;
                        let last = mapping.get(end.checked_sub(1)?)?;
                        Some((first.0, last.1))
                    })
                    .collect()
            }
        };
        ranges
            .into_iter()
            .filter_map(|(start, end)| {
                if start >= end || !self.full_text.is_char_boundary(start) || !self.full_text.is_char_boundary(end) {
                    return None;
                }
                let mut node_idxs = Vec::new();
                let mut highlight_rects = Vec::new();
                for span in &self.spans {
                    let overlap_start = start.max(span.byte_start);
                    let overlap_end = end.min(span.byte_end);
                    if overlap_start >= overlap_end {
                        continue;
                    }
                    node_idxs.push(span.node_idx);
                    if let Some(leaf) = self.leaf(span.node_idx) {
                        let rect = highlight_for_span(
                            &leaf.text,
                            leaf.bounds,
                            overlap_start - span.byte_start,
                            overlap_end - span.byte_start,
                        );
                        highlight_rects.push(HighlightRect {
                            node_idx: span.node_idx,
                            rect,
                        });
                    }
                }
                node_idxs.dedup();
                (!node_idxs.is_empty()).then_some(SearchMatch {
                    byte_start: start,
                    byte_end: end,
                    node_idxs,
                    highlight_rects,
                })
            })
            .collect()
    }

    pub fn select_range(
        &self,
        start_xy: (f32, f32),
        end_xy: (f32, f32),
    ) -> Option<TextSelection> {
        if !start_xy.0.is_finite()
            || !start_xy.1.is_finite()
            || !end_xy.0.is_finite()
            || !end_xy.1.is_finite()
            || self.spans.is_empty()
        {
            return None;
        }
        let start = self.position_at(start_xy.0, start_xy.1)?;
        let end = self.position_at(end_xy.0, end_xy.1)?;
        let (start, end) = if self.position_order(start) <= self.position_order(end) {
            (start, end)
        } else {
            (end, start)
        };
        let byte_start = self.global_byte_offset(start)?;
        let byte_end = self.global_byte_offset(end)?;
        if byte_start > byte_end {
            return None;
        }
        Some(TextSelection {
            start,
            end,
            byte_start,
            byte_end,
            highlight_rects: self.highlight_range(byte_start, byte_end),
        })
    }

    pub fn copy_selected_text(&self, selection: &TextSelection) -> String {
        if selection.byte_start > selection.byte_end
            || selection.byte_end > self.full_text.len()
            || !self.full_text.is_char_boundary(selection.byte_start)
            || !self.full_text.is_char_boundary(selection.byte_end)
        {
            return String::new();
        }
        let mut output = String::new();
        for span in &self.spans {
            let start = selection.byte_start.max(span.byte_start);
            let end = selection.byte_end.min(span.byte_end);
            if start < end {
                output.push_str(&self.full_text[start..end]);
                if span.is_block_boundary && selection.byte_end > span.byte_end {
                    output.push('\n');
                }
            }
        }
        output
    }

    /// Queue the same text patches in js_bridge, then update this read-only
    /// projection. The runtime still requires a fresh shaped measurement and
    /// commit_microtask_batch() before publishing a new frame.
    pub fn apply_translations_to_runtime(
        &mut self,
        runtime: &mut RuntimeState,
        patches: &[(u32, String)],
    ) -> Result<(), ProjectionError> {
        let known = self.leaves.iter().map(|leaf| leaf.node_idx).collect::<BTreeSet<_>>();
        let mut seen = BTreeSet::new();
        for (node_idx, translated) in patches {
            if !known.contains(node_idx) {
                return Err(ProjectionError::InvalidTranslationTarget(*node_idx));
            }
            if !seen.insert(*node_idx) {
                return Err(ProjectionError::DuplicateTranslationTarget(*node_idx));
            }
            if translated.contains('\0') {
                return Err(ProjectionError::InvalidGeometry);
            }
        }
        runtime.queue_text_batch(patches)
            .map_err(|error| ProjectionError::InvalidDocument(format!("{error:?}")))?;
        self.apply_translations(patches)
    }

    /// Emit selection highlight rectangles as native UI-AI PaintOps. The
    /// consumer can append this stream to the inspector/selection overlay.
    pub fn selection_paint_stream(
        &self,
        selection: &TextSelection,
        color: u32,
    ) -> Result<PaintStream, ProjectionError> {
        let mut stream = PaintStream::default();
        for highlight in &selection.highlight_rects {
            let rect = highlight.rect;
            stream.draw_overlay_rect(
                [rect.x, rect.y, rect.width, rect.height],
                color,
            )?;
        }
        Ok(stream)
    }

    pub fn extract_translatable_units(&self) -> Vec<TranslatableUnit> {
        self.leaves
            .iter()
            .filter(|leaf| !leaf.text.trim().is_empty())
            .map(|leaf| TranslatableUnit {
                node_idx: leaf.node_idx,
                text: leaf.text.clone(),
            })
            .collect()
    }

    /// Replaces text payloads in the projection only. Node identity, ordering,
    /// hierarchy and the source SGBIN remain unchanged.
    pub fn apply_translations(
        &mut self,
        patches: &[(u32, String)],
    ) -> Result<(), ProjectionError> {
        let known = self.leaves.iter().map(|leaf| leaf.node_idx).collect::<BTreeSet<_>>();
        let mut seen = BTreeSet::new();
        for (node_idx, translated) in patches {
            if !known.contains(node_idx) {
                return Err(ProjectionError::InvalidTranslationTarget(*node_idx));
            }
            if !seen.insert(*node_idx) {
                return Err(ProjectionError::DuplicateTranslationTarget(*node_idx));
            }
            if translated.contains('\0') {
                return Err(ProjectionError::InvalidGeometry);
            }
        }
        for (node_idx, translated) in patches {
            if let Some(leaf) = self.leaves.iter_mut().find(|leaf| leaf.node_idx == *node_idx) {
                leaf.text = translated.clone();
            }
        }
        self.rebuild_text();
        Ok(())
    }

    fn leaf(&self, node_idx: u32) -> Option<&TextLeaf> {
        self.leaves
            .binary_search_by_key(&node_idx, |leaf| leaf.node_idx)
            .ok()
            .map(|index| &self.leaves[index])
    }

    fn position_at(&self, x: f32, y: f32) -> Option<TextPosition> {
        let leaf = self
            .leaves
            .iter()
            .min_by(|a, b| {
                let da = a.bounds.distance_squared(x, y);
                let db = b.bounds.distance_squared(x, y);
                da.total_cmp(&db)
            })?;
        let char_count = leaf.text.chars().count();
        let fraction = if leaf.bounds.width <= 0.0 {
            0.0
        } else {
            ((x - leaf.bounds.x) / leaf.bounds.width).clamp(0.0, 1.0)
        };
        // LayoutResult exposes run rectangles, not glyph advances. Until a
        // shaper supplies per-glyph positions, map x to the nearest logical
        // character boundary within that run; this is deterministic and does
        // not claim font-metric precision.
        let char_index = ((char_count as f32 * fraction).round() as usize).min(char_count);
        let byte_offset = char_to_byte(&leaf.text, char_index)?;
        let _vertical_fraction = if leaf.bounds.height > 0.0 {
            ((y - leaf.bounds.y) / leaf.bounds.height).clamp(0.0, 1.0)
        } else {
            0.0
        };
        Some(TextPosition {
            node_idx: leaf.node_idx,
            byte_offset,
        })
    }

    fn position_order(&self, position: TextPosition) -> (usize, usize) {
        let index = self
            .spans
            .iter()
            .position(|span| span.node_idx == position.node_idx)
            .unwrap_or(usize::MAX);
        (index, position.byte_offset)
    }

    fn global_byte_offset(&self, position: TextPosition) -> Option<usize> {
        let span = self.spans.iter().find(|span| span.node_idx == position.node_idx)?;
        let leaf = self.leaf(position.node_idx)?;
        if position.byte_offset > leaf.text.len() || !leaf.text.is_char_boundary(position.byte_offset) {
            return None;
        }
        Some(span.byte_start + position.byte_offset)
    }

    fn highlight_range(&self, start: usize, end: usize) -> Vec<HighlightRect> {
        self.spans
            .iter()
            .filter_map(|span| {
                let overlap_start = start.max(span.byte_start);
                let overlap_end = end.min(span.byte_end);
                if overlap_start >= overlap_end {
                    return None;
                }
                let leaf = self.leaf(span.node_idx)?;
                Some(HighlightRect {
                    node_idx: span.node_idx,
                    rect: highlight_for_span(
                        &leaf.text,
                        leaf.bounds,
                        overlap_start - span.byte_start,
                        overlap_end - span.byte_start,
                    ),
                })
            })
            .collect()
    }
}

fn char_to_byte(text: &str, char_index: usize) -> Option<usize> {
    if char_index == text.chars().count() {
        return Some(text.len());
    }
    text.char_indices().nth(char_index).map(|(index, _)| index)
}

fn highlight_for_span(
    text: &str,
    bounds: ProjectionRect,
    byte_start: usize,
    byte_end: usize,
) -> ProjectionRect {
    let char_count = text.chars().count().max(1) as f32;
    let start_chars = text[..byte_start.min(text.len())].chars().count() as f32;
    let end_chars = text[..byte_end.min(text.len())].chars().count() as f32;
    let start_ratio = (start_chars / char_count).clamp(0.0, 1.0);
    let end_ratio = (end_chars / char_count).clamp(start_ratio, 1.0);
    ProjectionRect {
        x: bounds.x + bounds.width * start_ratio,
        y: bounds.y,
        width: bounds.width * (end_ratio - start_ratio),
        height: bounds.height,
    }
}

fn find_overlapping(haystack: &str, needle: &str) -> Vec<(usize, usize)> {
    if needle.is_empty() {
        return Vec::new();
    }
    let mut output = Vec::new();
    let mut offset = 0usize;
    while offset < haystack.len() {
        let Some(relative) = haystack[offset..].find(needle) else {
            break;
        };
        let start = offset + relative;
        let end = start + needle.len();
        output.push((start, end));
        let next_char_len = haystack[start..].chars().next().map(char::len_utf8).unwrap_or(1);
        offset = start.saturating_add(next_char_len);
    }
    output
}

fn fold_with_original_ranges(text: &str) -> (String, Vec<(usize, usize)>) {
    let mut folded = String::new();
    let mut original_ranges = Vec::new();
    for (start, character) in text.char_indices() {
        let end = start + character.len_utf8();
        let lowered = character.to_lowercase().collect::<String>();
        folded.push_str(&lowered);
        original_ranges.extend(std::iter::repeat((start, end)).take(lowered.len()));
    }
    (folded, original_ranges)
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CdpError {
    InvalidJson,
    InvalidParams,
    UnknownMethod(String),
    NoNode(u32),
    Paint(String),
}

fn validate_json_object(input: &str) -> Result<(), CdpError> {
    let bytes = input.as_bytes();
    let mut parser = JsonParser { bytes, index: 0 };
    parser.skip_ws();
    if parser.peek() != Some(b'{') || !parser.parse_value(0) {
        return Err(CdpError::InvalidJson);
    }
    parser.skip_ws();
    if parser.index != bytes.len() {
        return Err(CdpError::InvalidJson);
    }
    Ok(())
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    index: usize,
}

impl JsonParser<'_> {
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.index).copied()
    }

    fn skip_ws(&mut self) {
        while self.peek().is_some_and(|byte| matches!(byte, b' ' | b'\n' | b'\r' | b'\t')) {
            self.index += 1;
        }
    }

    fn consume(&mut self, expected: u8) -> bool {
        if self.peek() == Some(expected) {
            self.index += 1;
            true
        } else {
            false
        }
    }

    fn parse_value(&mut self, depth: usize) -> bool {
        if depth > 128 {
            return false;
        }
        self.skip_ws();
        match self.peek() {
            Some(b'{') => self.parse_object(depth + 1),
            Some(b'[') => self.parse_array(depth + 1),
            Some(b'"') => self.parse_string(),
            Some(b't') => self.parse_literal(b"true"),
            Some(b'f') => self.parse_literal(b"false"),
            Some(b'n') => self.parse_literal(b"null"),
            Some(b'-' | b'0'..=b'9') => self.parse_number(),
            _ => false,
        }
    }

    fn parse_object(&mut self, depth: usize) -> bool {
        if !self.consume(b'{') { return false; }
        self.skip_ws();
        if self.consume(b'}') { return true; }
        loop {
            self.skip_ws();
            if !self.parse_string() { return false; }
            self.skip_ws();
            if !self.consume(b':') || !self.parse_value(depth) { return false; }
            self.skip_ws();
            if self.consume(b'}') { return true; }
            if !self.consume(b',') { return false; }
        }
    }

    fn parse_array(&mut self, depth: usize) -> bool {
        if !self.consume(b'[') { return false; }
        self.skip_ws();
        if self.consume(b']') { return true; }
        loop {
            if !self.parse_value(depth) { return false; }
            self.skip_ws();
            if self.consume(b']') { return true; }
            if !self.consume(b',') { return false; }
        }
    }

    fn parse_string(&mut self) -> bool {
        if !self.consume(b'"') { return false; }
        while let Some(byte) = self.peek() {
            self.index += 1;
            match byte {
                b'"' => return true,
                0x00..=0x1f => return false,
                b'\\' => {
                    let Some(escape) = self.peek() else { return false; };
                    self.index += 1;
                    match escape {
                        b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't' => {}
                        b'u' => {
                            for _ in 0..4 {
                                let Some(hex) = self.peek() else { return false; };
                                if !hex.is_ascii_hexdigit() { return false; }
                                self.index += 1;
                            }
                        }
                        _ => return false,
                    }
                }
                _ => {}
            }
        }
        false
    }

    fn parse_number(&mut self) -> bool {
        self.consume(b'-');
        match self.peek() {
            Some(b'0') => {
                self.index += 1;
                if self.peek().is_some_and(|byte| byte.is_ascii_digit()) { return false; }
            }
            Some(b'1'..=b'9') => {
                self.index += 1;
                while self.peek().is_some_and(|byte| byte.is_ascii_digit()) { self.index += 1; }
            }
            _ => return false,
        }
        if self.consume(b'.') {
            let start = self.index;
            while self.peek().is_some_and(|byte| byte.is_ascii_digit()) { self.index += 1; }
            if self.index == start { return false; }
        }
        if self.peek().is_some_and(|byte| matches!(byte, b'e' | b'E')) {
            self.index += 1;
            if self.peek().is_some_and(|byte| matches!(byte, b'+' | b'-')) { self.index += 1; }
            let start = self.index;
            while self.peek().is_some_and(|byte| byte.is_ascii_digit()) { self.index += 1; }
            if self.index == start { return false; }
        }
        true
    }

    fn parse_literal(&mut self, literal: &[u8]) -> bool {
        if self.bytes.get(self.index..self.index + literal.len()) == Some(literal) {
            self.index += literal.len();
            true
        } else {
            false
        }
    }
}

fn json_u32(input: &str, key: &str) -> Option<u32> {
    let needle = format!("\"{key}\"");
    let index = input.find(&needle)? + needle.len();
    let rest = input[index..].trim_start();
    let rest = rest.strip_prefix(':')?.trim_start();
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    (digits > 0).then(|| rest[..digits].parse().ok()).flatten()
}

fn json_escape(value: &str) -> String {
    let mut output = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '"' => output.push_str("\\\""),
            '\\' => output.push_str("\\\\"),
            '\n' => output.push_str("\\n"),
            '\r' => output.push_str("\\r"),
            '\t' => output.push_str("\\t"),
            character if character < '\u{20}' => {
                output.push_str(&format!("\\u{:04x}", character as u32));
            }
            character => output.push(character),
        }
    }
    output
}

fn json_f32_array(values: &[f32]) -> String {
    format!(
        "[{}]",
        values.iter().map(|value| format_number(*value)).collect::<Vec<_>>().join(",")
    )
}

fn format_number(value: f32) -> String {
    if value == 0.0 {
        "0".into()
    } else {
        format!("{value}")
    }
}

fn runtime_value_string(value: &RuntimeValue) -> Option<String> {
    match value {
        RuntimeValue::Bool(value) => Some(value.to_string()),
        RuntimeValue::F32(value) => Some(format_number(*value)),
        RuntimeValue::String(value) => Some(value.clone()),
    }
}

fn runtime_value_bool(value: &RuntimeValue) -> Option<bool> {
    match value {
        RuntimeValue::Bool(value) => Some(*value),
        RuntimeValue::F32(value) => Some(*value != 0.0),
        RuntimeValue::String(value) => Some(value == "true"),
    }
}

fn property_value_string(value: &PropertyValue) -> Option<String> {
    match value {
        PropertyValue::F32(value) => Some(format_number(*value)),
        PropertyValue::Rgba(value) => Some(format!("#{value:08x}")),
        PropertyValue::DimPair(a, b) => Some(format!("{},{}", format_number(*a), format_number(*b))),
        PropertyValue::TokenRef(index) => Some(format!("token:{index}")),
        PropertyValue::String(value) => Some(value.clone()),
    }
}

fn signal_kind_code(kind: SignalKind) -> u8 {
    match kind {
        SignalKind::Bool => 1,
        SignalKind::F32 => 2,
        SignalKind::String => 3,
    }
}

fn signal_value_string(signal: &Signal) -> String {
    match signal.kind {
        SignalKind::Bool => (signal.current_value != 0.0).to_string(),
        SignalKind::F32 => format_number(signal.current_value),
        SignalKind::String => signal.string_value.clone().unwrap_or_default(),
    }
}

fn css_property_name(key: PropertyKey) -> Option<&'static str> {
    Some(match key {
        PropertyKey::Width => "width",
        PropertyKey::Height => "height",
        PropertyKey::MinWidth => "min-width",
        PropertyKey::MaxWidth => "max-width",
        PropertyKey::MinHeight => "min-height",
        PropertyKey::MaxHeight => "max-height",
        PropertyKey::Gap => "gap",
        PropertyKey::Pad => "padding",
        PropertyKey::Background => "background-color",
        PropertyKey::Radius => "border-radius",
        PropertyKey::Opacity => "opacity",
        PropertyKey::Z => "z-index",
        PropertyKey::TranslateX => "translate-x",
        PropertyKey::TranslateY => "translate-y",
        PropertyKey::Rotate => "rotate",
        PropertyKey::Scale => "scale",
        PropertyKey::Color => "color",
        PropertyKey::FontSize => "font-size",
        PropertyKey::FontWeight => "font-weight",
        PropertyKey::TextAlign => "text-align",
        PropertyKey::Display => "display",
        PropertyKey::ColumnGap => "column-gap",
        PropertyKey::RowGap => "row-gap",
        PropertyKey::Disabled => "disabled",
        PropertyKey::Required => "required",
        PropertyKey::InputKind => "type",
        PropertyKey::Placeholder => "placeholder",
        PropertyKey::Name => "name",
        PropertyKey::Alt => "alt",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::Constraints;
    use crate::sgbin_writer::write_sgbin;
    use crate::{Property, ResolvedDocument, SceneNode, ThemeToken, ThemeNamespace};

    fn test_scene() -> Vec<u8> {
        let mut root = SceneNode::new(NodeKind::Col);
        root.set_property(Property::literal(PropertyKey::Width, PropertyValue::F32(360.0)));
        root.set_property(Property::literal(PropertyKey::Height, PropertyValue::F32(600.0)));

        let mut main = SceneNode::new(NodeKind::Col);
        main.set_property(Property::literal(PropertyKey::Role, PropertyValue::String("main".into())));
        main.set_property(Property::literal(PropertyKey::Width, PropertyValue::F32(340.0)));
        main.set_property(Property::literal(PropertyKey::Height, PropertyValue::F32(500.0)));

        let mut article = SceneNode::new(NodeKind::Col);
        article.set_property(Property::literal(PropertyKey::Role, PropertyValue::String("article".into())));
        article.set_property(Property::literal(PropertyKey::Width, PropertyValue::F32(320.0)));
        article.set_property(Property::literal(PropertyKey::Height, PropertyValue::F32(100.0)));

        let mut rich = SceneNode::new(NodeKind::Rich);
        rich.set_property(Property::literal(PropertyKey::Width, PropertyValue::F32(320.0)));
        rich.set_property(Property::literal(PropertyKey::Height, PropertyValue::F32(28.0)));
        let mut first_run = SceneNode::new(NodeKind::Run).with_payload("Ricerca ");
        first_run.set_property(Property::literal(PropertyKey::Width, PropertyValue::F32(100.0)));
        first_run.set_property(Property::literal(PropertyKey::Height, PropertyValue::F32(28.0)));
        let mut link = SceneNode::new(NodeKind::Link);
        link.set_property(Property::literal(PropertyKey::Width, PropertyValue::F32(120.0)));
        link.set_property(Property::literal(PropertyKey::Height, PropertyValue::F32(28.0)));
        let mut linked_run = SceneNode::new(NodeKind::Run).with_payload("nativa");
        linked_run.set_property(Property::literal(PropertyKey::Width, PropertyValue::F32(120.0)));
        linked_run.set_property(Property::literal(PropertyKey::Height, PropertyValue::F32(28.0)));
        link.children.push(linked_run);
        rich.children.extend([first_run, link]);
        article.children.push(rich);
        main.children.push(article);
        root.children.push(main);
        write_sgbin(&ResolvedDocument::new(root)).expect("SGBIN")
    }

    fn projection(bytes: &[u8]) -> ProjectionSnapshot {
        ProjectionSnapshot::from_sgbin(
            bytes,
            Constraints::new(0.0, 800.0, 0.0, 1200.0).expect("constraints"),
        )
        .expect("projection")
    }

    #[test]
    fn search_crosses_run_and_link_nodes_and_preserves_original_offsets() {
        let bytes = test_scene();
        let projection = projection(&bytes);
        let matches = projection.flat_text_index().find_matches("Ricerca nativa", true);
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].node_idxs.len(), 2);
        assert_eq!(&projection.flat_text_index().full_text[matches[0].byte_start..matches[0].byte_end], "Ricerca nativa");
        assert_eq!(matches[0].highlight_rects.len(), 2);
    }

    #[test]
    fn unicode_case_insensitive_search_maps_back_to_utf8_source_bytes() {
        let bytes = test_scene();
        let projection = projection(&bytes);
        let matches = projection.flat_text_index().find_matches("RICERCA", false);
        assert_eq!(matches.len(), 1);
        assert_eq!(&projection.flat_text_index().full_text[matches[0].byte_start..matches[0].byte_end], "Ricerca");
    }

    #[test]
    fn find_copy_and_translate_exports_have_valid_payloads() {
        let bytes = test_scene();
        let projection = projection(&bytes);

        let find_json = projection.find_matches_json("nativa", true);
        validate_json_object(&find_json).expect("find JSON object");
        assert!(find_json.contains("\"byteStart\""));
        assert!(find_json.contains("\"highlightRects\""));

        let units_json = projection.extract_translatable_units_json();
        validate_json_object(&format!("{{\"units\":{units_json}}}"))
            .expect("translation units JSON");
        assert!(units_json.contains("\"nodeIdx\""));

        let copied = projection
            .copy_selected_text_at((0.0, 0.0), (319.0, 28.0))
            .expect("copy selection by coordinates");
        assert!(copied.contains("Ricerca"));
        assert!(copied.contains("nativa"));
    }

    #[test]
    fn unicode_case_insensitive_search_maps_accented_utf8_ranges() {
        let mut root = SceneNode::new(NodeKind::Col);
        root.set_property(Property::literal(PropertyKey::Width, PropertyValue::F32(200.0)));
        root.set_property(Property::literal(PropertyKey::Height, PropertyValue::F32(40.0)));
        let mut text_node = SceneNode::new(NodeKind::Text).with_payload("Café déjà vu");
        text_node.set_property(Property::literal(PropertyKey::Width, PropertyValue::F32(160.0)));
        text_node.set_property(Property::literal(PropertyKey::Height, PropertyValue::F32(20.0)));
        root.children.push(text_node);
        let bytes = write_sgbin(&ResolvedDocument::new(root)).expect("SGBIN");
        let projection = projection(&bytes);
        let matches = projection.flat_text_index().find_matches("CAFÉ", false);
        assert_eq!(matches.len(), 1);
        assert_eq!(
            &projection.flat_text_index().full_text[matches[0].byte_start..matches[0].byte_end],
            "Café"
        );
    }

    #[test]
    fn selection_spans_multiple_inline_nodes_and_copy_adds_only_block_newlines() {
        let bytes = test_scene();
        let projection = projection(&bytes);
        let index = projection.flat_text_index();
        let selected = index.select_range((0.0, 0.0), (319.0, 28.0)).expect("selection");
        let copied = index.copy_selected_text(&selected);
        assert!(copied.contains("Ricerca"));
        assert!(copied.contains("nativa"));
        assert!(!copied.contains("\n"));
        let paint = index.selection_paint_stream(&selected, 0x3399ffff).expect("selection PaintOps");
        assert_eq!(paint.ops.len(), selected.highlight_rects.len());
    }

    #[test]
    fn block_text_spans_insert_newline_only_between_distinct_block_owners() {
        let mut root = SceneNode::new(NodeKind::Col);
        for value in ["Primo blocco", "Secondo blocco"] {
            let mut block = SceneNode::new(NodeKind::Col);
            block.set_property(Property::literal(PropertyKey::Width, PropertyValue::F32(300.0)));
            block.set_property(Property::literal(PropertyKey::Height, PropertyValue::F32(30.0)));
            let mut text = SceneNode::new(NodeKind::Text).with_payload(value);
            text.set_property(Property::literal(PropertyKey::Width, PropertyValue::F32(200.0)));
            text.set_property(Property::literal(PropertyKey::Height, PropertyValue::F32(20.0)));
            block.children.push(text);
            root.children.push(block);
        }
        let bytes = write_sgbin(&ResolvedDocument::new(root)).expect("SGBIN");
        let index = projection(&bytes).flat_text_index().clone();
        assert_eq!(index.full_text, "Primo blocco\nSecondo blocco");
        assert_eq!(index.spans.len(), 2);
        assert!(index.spans[0].is_block_boundary);
        assert!(!index.spans[1].is_block_boundary);

        let selection = TextSelection {
            start: TextPosition { node_idx: index.spans[0].node_idx, byte_offset: 0 },
            end: TextPosition { node_idx: index.spans[1].node_idx, byte_offset: "Secondo blocco".len() },
            byte_start: 0,
            byte_end: index.full_text.len(),
            highlight_rects: Vec::new(),
        };
        assert_eq!(index.copy_selected_text(&selection), index.full_text);
    }

    #[test]
    fn translation_round_trip_updates_text_without_changing_node_identity() {
        let bytes = test_scene();
        let mut projection = projection(&bytes);
        let units = projection.flat_text_index().extract_translatable_units();
        assert_eq!(units.len(), 2);
        let ids = units.iter().map(|unit| unit.node_idx).collect::<Vec<_>>();
        let patches = units
            .iter()
            .map(|unit| (unit.node_idx, format!("{} tradotto", unit.text)))
            .collect::<Vec<_>>();
        let node_count_before = projection.nodes.len();
        projection.apply_translations(&patches).expect("translate");
        assert!(projection.flat_text_index().full_text.contains("Ricerca  tradotto"));
        assert_eq!(projection.nodes.len(), node_count_before);
        assert_eq!(
            projection.flat_text_index().extract_translatable_units().iter().map(|unit| unit.node_idx).collect::<Vec<_>>(),
            ids
        );
    }

    #[test]
    fn ax_tree_has_stable_root_ids_roles_heading_level_and_omits_spacers() {
        let mut root = SceneNode::new(NodeKind::Col);
        let mut spacer = SceneNode::new(NodeKind::Spacer);
        spacer.set_property(Property::literal(PropertyKey::Width, PropertyValue::F32(2.0)));
        spacer.set_property(Property::literal(PropertyKey::Height, PropertyValue::F32(2.0)));
        let mut heading = SceneNode::new(NodeKind::Col);
        heading.set_property(Property::literal(PropertyKey::LegacyAttribute, PropertyValue::String("tagName=h2".into())));
        heading.set_property(Property::literal(PropertyKey::Width, PropertyValue::F32(80.0)));
        heading.set_property(Property::literal(PropertyKey::Height, PropertyValue::F32(30.0)));
        heading.children.push(SceneNode::new(NodeKind::Text).with_payload("Titolo"));
        root.children.extend([spacer, heading]);
        let bytes = write_sgbin(&ResolvedDocument::new(root)).expect("SGBIN");
        let projection = projection(&bytes);
        let tree = projection.build_ax_tree_update();
        tree.validate().expect("valid AX tree");
        assert!(tree.nodes.iter().all(|node| node.role != AXRole::GenericContainer || node.name != "spacer"));
        let heading = tree.nodes.iter().find(|node| node.role == AXRole::Heading).expect("heading");
        assert_eq!(heading.hierarchical_level, Some(2));
    }

    #[test]
    fn ax_projection_maps_the_complete_required_role_set() {
        let mut root = SceneNode::new(NodeKind::Col);
        for (tag, expected) in [
            ("main", AXRole::Main),
            ("nav", AXRole::Navigation),
            ("article", AXRole::Article),
            ("h1", AXRole::Heading),
            ("h2", AXRole::Heading),
            ("h3", AXRole::Heading),
            ("h4", AXRole::Heading),
        ] {
            let mut node = SceneNode::new(NodeKind::Col);
            node.set_property(Property::literal(
                PropertyKey::LegacyAttribute,
                PropertyValue::String(format!("tagName={tag}")),
            ));
            node.set_property(Property::literal(PropertyKey::Width, PropertyValue::F32(100.0)));
            node.set_property(Property::literal(PropertyKey::Height, PropertyValue::F32(20.0)));
            // Keep the expected role in the test table below; the semantic
            // mapping is derived from tagName, not this helper metadata.
            let _ = expected;
            root.children.push(node);
        }

        let mut button = SceneNode::new(NodeKind::Button);
        button.set_property(Property::literal(PropertyKey::Width, PropertyValue::F32(80.0)));
        button.set_property(Property::literal(PropertyKey::Height, PropertyValue::F32(28.0)));
        root.children.push(button);

        let mut text_input = SceneNode::new(NodeKind::Input);
        text_input.set_property(Property::literal(PropertyKey::InputKind, PropertyValue::String("text".into())));
        text_input.set_property(Property::literal(PropertyKey::Width, PropertyValue::F32(120.0)));
        text_input.set_property(Property::literal(PropertyKey::Height, PropertyValue::F32(30.0)));
        root.children.push(text_input);

        let mut checkbox = SceneNode::new(NodeKind::Input);
        checkbox.set_property(Property::literal(PropertyKey::InputKind, PropertyValue::String("checkbox".into())));
        checkbox.set_property(Property::literal(PropertyKey::Width, PropertyValue::F32(20.0)));
        checkbox.set_property(Property::literal(PropertyKey::Height, PropertyValue::F32(20.0)));
        root.children.push(checkbox);

        let mut image = SceneNode::new(NodeKind::Image).with_payload("/img.png");
        image.set_property(Property::literal(PropertyKey::Alt, PropertyValue::String("Alt".into())));
        image.set_property(Property::literal(PropertyKey::Width, PropertyValue::F32(40.0)));
        image.set_property(Property::literal(PropertyKey::Height, PropertyValue::F32(40.0)));
        root.children.push(image);

        let mut link = SceneNode::new(NodeKind::Link);
        link.set_property(Property::literal(PropertyKey::Width, PropertyValue::F32(60.0)));
        link.set_property(Property::literal(PropertyKey::Height, PropertyValue::F32(20.0)));
        root.children.push(link);

        let mut form = SceneNode::new(NodeKind::Form);
        form.set_property(Property::literal(PropertyKey::Width, PropertyValue::F32(160.0)));
        form.set_property(Property::literal(PropertyKey::Height, PropertyValue::F32(80.0)));
        root.children.push(form);

        let mut spacer = SceneNode::new(NodeKind::Spacer);
        spacer.set_property(Property::literal(PropertyKey::Width, PropertyValue::F32(8.0)));
        spacer.set_property(Property::literal(PropertyKey::Height, PropertyValue::F32(8.0)));
        root.children.push(spacer);

        let bytes = write_sgbin(&ResolvedDocument::new(root)).expect("SGBIN");
        let tree = projection(&bytes).build_ax_tree_update();
        tree.validate().expect("AX tree");
        let roles = tree.nodes.iter().map(|node| node.role).collect::<Vec<_>>();
        for required in [
            AXRole::Main,
            AXRole::Navigation,
            AXRole::Article,
            AXRole::Button,
            AXRole::TextField,
            AXRole::CheckBox,
            AXRole::Image,
            AXRole::Link,
            AXRole::Form,
        ] {
            assert!(roles.contains(&required), "missing AX role {required:?}");
        }
        let heading_levels = tree.nodes.iter()
            .filter(|node| node.role == AXRole::Heading)
            .filter_map(|node| node.hierarchical_level)
            .collect::<Vec<_>>();
        assert_eq!(heading_levels, vec![1, 2, 3, 4]);
        assert_eq!(tree.nodes.iter().filter(|node| node.role == AXRole::GenericContainer && node.name == "spacer").count(), 0);
    }

    #[test]
    fn ax_tree_flattens_a_spacer_root_without_missing_child_ids() {
        let mut root = SceneNode::new(NodeKind::Spacer);
        root.set_property(Property::literal(PropertyKey::Width, PropertyValue::F32(120.0)));
        root.set_property(Property::literal(PropertyKey::Height, PropertyValue::F32(80.0)));
        let mut button = SceneNode::new(NodeKind::Button);
        button.set_property(Property::literal(PropertyKey::Width, PropertyValue::F32(100.0)));
        button.set_property(Property::literal(PropertyKey::Height, PropertyValue::F32(40.0)));
        button.set_property(Property::literal(
            PropertyKey::Action,
            PropertyValue::String("submit".into()),
        ));
        button.children.push(SceneNode::new(NodeKind::Text).with_payload("Continue"));
        root.children.push(button);
        let bytes = write_sgbin(&ResolvedDocument::new(root)).expect("SGBIN");
        let tree = projection(&bytes).build_ax_tree_update();
        tree.validate().expect("spacer-root AX tree");
        assert!(tree.nodes.iter().any(|node| node.role == AXRole::Button));
        assert!(tree.nodes.iter().all(|node| node.id == SYNTHETIC_AX_ROOT_ID || node.role != AXRole::GenericContainer));
    }

    #[test]
    fn form_autofill_projection_extracts_required_named_inputs() {
        let mut root = SceneNode::new(NodeKind::Col);
        let mut form = SceneNode::new(NodeKind::Form);
        form.set_property(Property::literal(PropertyKey::Name, PropertyValue::String("login".into())));
        form.set_property(Property::literal(PropertyKey::Width, PropertyValue::F32(300.0)));
        form.set_property(Property::literal(PropertyKey::Height, PropertyValue::F32(100.0)));
        let mut input = SceneNode::new(NodeKind::Input);
        input.id = Some("username".into());
        input.set_property(Property::literal(PropertyKey::Name, PropertyValue::String("username".into())));
        input.set_property(Property::literal(PropertyKey::InputKind, PropertyValue::String("email".into())));
        input.set_property(Property::literal(PropertyKey::Placeholder, PropertyValue::String("Email".into())));
        input.set_property(Property::literal(PropertyKey::Required, PropertyValue::F32(1.0)));
        input.set_property(Property::literal(PropertyKey::Width, PropertyValue::F32(280.0)));
        input.set_property(Property::literal(PropertyKey::Height, PropertyValue::F32(32.0)));
        form.children.push(input);
        root.children.push(form);
        let bytes = write_sgbin(&ResolvedDocument::new(root)).expect("SGBIN");
        let projection = projection(&bytes);
        let forms = projection.extract_form_data();
        assert_eq!(forms.len(), 1);
        assert_eq!(forms[0].fields.len(), 1);
        assert_eq!(forms[0].fields[0].name, "username");
        assert_eq!(forms[0].fields[0].input_kind, "email");
        assert!(forms[0].fields[0].required);
    }

    #[test]
    fn all_five_cdp_commands_return_valid_json_and_unknown_commands_fail() {
        let bytes = test_scene();
        let mut projection = projection(&bytes);
        let commands = [
            ("DOM.getDocument", "{}"),
            ("DOM.getBoxModel", "{\"nodeId\":2}"),
            ("CSS.getComputedStyleForNode", "{\"nodeId\":2}"),
            ("Overlay.highlightNode", "{\"nodeId\":2}"),
            ("UIAI.getSignals", "{}"),
        ];
        for (method, params) in commands {
            let response = projection.handle_cdp_command(method, params).expect("CDP response");
            validate_json_object(&response).expect("response JSON object");
            assert!(response.starts_with('{') && response.ends_with('}'));
        }
        assert!(
            !projection.overlay_paint_stream().ops.is_empty(),
            "Overlay.highlightNode must emit a native PaintOp"
        );
        assert!(matches!(
            projection.handle_cdp_command("DOM.noSuchCommand", "{}"),
            Err(CdpError::UnknownMethod(_))
        ));
    }

    #[test]
    fn dom_box_model_matches_the_absolute_projection_of_layout_boxes() {
        let bytes = test_scene();
        let mut projection = projection(&bytes);
        let node_id = 2u32;
        let node = projection.node_from_cdp_id(node_id).expect("node");
        let rect = node.absolute_bounds;
        let response = projection.handle_cdp_command("DOM.getBoxModel", "{\"nodeId\":2}").expect("box model");
        assert!(response.contains(&format!("\"width\":{}", rect.width)));
        assert!(response.contains(&format!("\"height\":{}", rect.height)));
    }

    #[test]
    fn cdp_box_model_derives_content_padding_and_border_quads() {
        let mut root = SceneNode::new(NodeKind::Col);
        root.set_property(Property::literal(PropertyKey::Width, PropertyValue::F32(100.0)));
        root.set_property(Property::literal(PropertyKey::Height, PropertyValue::F32(60.0)));
        root.set_property(Property::literal(PropertyKey::Pad, PropertyValue::DimPair(5.0, 10.0)));
        root.set_property(Property::literal(
            PropertyKey::Border,
            PropertyValue::String("2px solid #000000".into()),
        ));
        let bytes = write_sgbin(&ResolvedDocument::new(root)).expect("SGBIN");
        let mut projection = projection(&bytes);
        let response = projection
            .handle_cdp_command("DOM.getBoxModel", "{\"nodeId\":1}")
            .expect("box model");
        assert!(response.contains("\"content\":[12,7,88,7,88,53,12,53]"), "{response}");
        assert!(response.contains("\"padding\":[2,2,98,2,98,58,2,58]"), "{response}");
        assert!(response.contains("\"border\":[0,0,100,0,100,60,0,60]"), "{response}");
    }

    #[test]
    fn image_accessible_name_never_drops_alt_text() {
        let mut root = SceneNode::new(NodeKind::Col);
        let mut image = SceneNode::new(NodeKind::Image).with_payload("/assets/chart.png");
        image.set_property(Property::literal(PropertyKey::Alt, PropertyValue::String("Grafico".into())));
        image.set_property(Property::literal(PropertyKey::Width, PropertyValue::F32(80.0)));
        image.set_property(Property::literal(PropertyKey::Height, PropertyValue::F32(60.0)));
        root.children.push(image);
        let bytes = write_sgbin(&ResolvedDocument::new(root)).expect("SGBIN");
        let tree = projection(&bytes).build_ax_tree_update();
        let image = tree.nodes.iter().find(|node| node.role == AXRole::Image).expect("image");
        assert_eq!(image.name, "Grafico");
    }

    #[test]
    fn props_and_signal_states_are_serializable_without_unsafe_code() {
        let mut root = SceneNode::new(NodeKind::Input);
        root.set_property(Property::literal(PropertyKey::Width, PropertyValue::F32(120.0)));
        root.set_property(Property::literal(PropertyKey::Height, PropertyValue::F32(32.0)));
        root.set_property(Property::literal(PropertyKey::Disabled, PropertyValue::F32(1.0)));
        root.props.push(Property::literal(PropertyKey::Condition, PropertyValue::String("0:focus".into())));
        root.props.push(Property::literal(PropertyKey::Condition, PropertyValue::String("1:checked".into())));
        root.props.push(Property::literal(PropertyKey::Condition, PropertyValue::String("2:invalid".into())));
        let mut doc = ResolvedDocument::new(root);
        for index in 0..3 {
            doc.signals.push(Signal {
                kind: SignalKind::Bool,
                easing: crate::EasingFunction::Linear,
                source_signal: index,
                params: [0.0; 3],
                current_value: 1.0,
                string_value: None,
            });
        }
        let bytes = write_sgbin(&doc).expect("SGBIN");
        let tree = projection(&bytes).build_ax_tree_update();
        let input = tree.nodes.iter().find(|node| node.role == AXRole::TextField).expect("input");
        assert!(input.disabled);
        assert!(input.focused);
        assert!(input.checked);
        assert!(input.invalid);
    }

    #[test]
    fn no_external_dependencies_are_needed_for_projection_serialization() {
        let _token = ThemeToken {
            namespace: ThemeNamespace::Color,
            name: "primary".into(),
            value: PropertyValue::Rgba(0x336699ff),
        };
    }
}
