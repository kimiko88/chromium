// Copyright 2026
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#![forbid(unsafe_code)]

//! Small JavaScript-facing runtime state for native UI-AI and converted legacy
//! pages. The immutable SGBIN buffer is the base scene. Runtime changes live in
//! SignalSlot and DynamicPatchTable; no mutable DOM is created here.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use crate::html_css_converter::{
    ClassStateMap, ConvertedPage, ClassStateBinding,
};
use crate::layout::{
    compute_layout_with_overrides, Constraints, LayoutBox, LayoutError, LayoutResult,
};
use crate::parser::ParsedDocument;
use crate::paint_emitter::{emit_paint_ops, PaintStream};
use crate::sgbin::{SceneGraphView, SgbinParseError};
use crate::sgbin_writer::write_sgbin;
use crate::{
    BindingMode, NodeKind, Property, PropertyKey, PropertyValue, ResolvedDocument,
    SceneNode, Signal, SignalKind,
};

pub type LegacyIdMap = BTreeMap<String, u32>;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum DirtyFlag {
    Clean = 0,
    CompositorOnly = 1,
    LayoutRequired = 2,
}

impl Default for DirtyFlag {
    fn default() -> Self { Self::Clean }
}

impl DirtyFlag {
    fn merge(&mut self, other: Self) {
        if other > *self {
            *self = other;
        }
    }

    pub const fn requires_layout(self) -> bool {
        matches!(self, Self::LayoutRequired)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum RuntimeValue {
    Bool(bool),
    F32(f32),
    String(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct SignalSlot {
    pub name: Option<String>,
    pub signal: Signal,
}

impl SignalSlot {
    pub fn value(&self) -> RuntimeValue {
        match self.signal.kind {
            SignalKind::Bool => RuntimeValue::Bool(self.signal.current_value != 0.0),
            SignalKind::F32 => RuntimeValue::F32(self.signal.current_value),
            SignalKind::String => RuntimeValue::String(
                self.signal.string_value.clone().unwrap_or_default(),
            ),
        }
    }

    fn set(&mut self, value: RuntimeValue, index: u32) -> Result<(), RuntimeError> {
        match (self.signal.kind, value) {
            (SignalKind::Bool, RuntimeValue::Bool(value)) => {
                self.signal.current_value = if value { 1.0 } else { 0.0 };
                self.signal.string_value = None;
            }
            (SignalKind::F32, RuntimeValue::F32(value)) if value.is_finite() => {
                self.signal.current_value = value;
                self.signal.string_value = None;
            }
            (SignalKind::String, RuntimeValue::String(value)) => {
                self.signal.current_value = 0.0;
                self.signal.string_value = Some(value);
            }
            _ => return Err(RuntimeError::InvalidSignalValue(index)),
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct DynamicPatch {
    pub text: Option<String>,
    pub value: Option<String>,
    pub properties: BTreeMap<PropertyKey, PropertyValue>,
    pub classes: BTreeMap<String, bool>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct DynamicPatchTable {
    entries: BTreeMap<usize, DynamicPatch>,
}

impl DynamicPatchTable {
    pub fn get(&self, node_idx: usize) -> Option<&DynamicPatch> {
        self.entries.get(&node_idx)
    }

    pub fn iter(&self) -> impl Iterator<Item = (usize, &DynamicPatch)> {
        self.entries.iter().map(|(index, patch)| (*index, patch))
    }

    fn for_node_mut(&mut self, node_idx: usize) -> &mut DynamicPatch {
        self.entries.entry(node_idx).or_default()
    }

    fn layout_overrides(&self) -> Vec<(usize, PropertyKey, PropertyValue)> {
        self.entries.iter().flat_map(|(node_idx, patch)| {
            patch.properties.iter().map(move |(key, value)| {
                (*node_idx, *key, value.clone())
            })
        }).collect()
    }
}

/// A compositor transform used only by input hit-testing. It is intentionally
/// independent of LayoutResult: transform mutations never trigger layout.
#[derive(Clone, Copy, Debug, PartialEq)]
struct AffineTransform {
    a: f32, b: f32, c: f32, d: f32, e: f32, f: f32,
}

impl AffineTransform {
    const IDENTITY: Self = Self {
        a: 1.0, b: 0.0, c: 0.0, d: 1.0, e: 0.0, f: 0.0,
    };

    // Compose through rhs first, then self.
    fn multiply(self, rhs: Self) -> Self {
        Self {
            a: self.a * rhs.a + self.c * rhs.b,
            b: self.b * rhs.a + self.d * rhs.b,
            c: self.a * rhs.c + self.c * rhs.d,
            d: self.b * rhs.c + self.d * rhs.d,
            e: self.a * rhs.e + self.c * rhs.f + self.e,
            f: self.b * rhs.e + self.d * rhs.f + self.f,
        }
    }

    fn around_box(bounds: LayoutBox, tx: f32, ty: f32, rotate: f32, scale: f32) -> Self {
        let radians = rotate.to_radians();
        let (sin, cos) = radians.sin_cos();
        // Positive CSS rotation is clockwise in screen coordinates (Y down).
        let a = cos * scale;
        let b = sin * scale;
        let c = -sin * scale;
        let d = cos * scale;
        let cx = bounds.x + bounds.width * 0.5;
        let cy = bounds.y + bounds.height * 0.5;
        Self {
            a, b, c, d,
            e: cx + tx - a * cx - c * cy,
            f: cy + ty - b * cx - d * cy,
        }
    }

    fn inverse_point(self, x: f32, y: f32) -> Option<(f32, f32)> {
        let determinant = self.a * self.d - self.b * self.c;
        if !determinant.is_finite() || determinant.abs() <= f32::EPSILON {
            return None;
        }
        let px = x - self.e;
        let py = y - self.f;
        let local_x = (self.d * px - self.c * py) / determinant;
        let local_y = (-self.b * px + self.a * py) / determinant;
        (local_x.is_finite() && local_y.is_finite()).then_some((local_x, local_y))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PointerEventKind {
    Click,
    Move,
    Enter,
    Leave,
}

impl PointerEventKind {
    fn event_name(self) -> &'static str {
        match self {
            Self::Click => "click",
            Self::Move => "pointermove",
            Self::Enter => "pointerenter",
            Self::Leave => "pointerleave",
        }
    }

    fn action_key(self) -> PropertyKey {
        match self {
            Self::Move | Self::Enter | Self::Leave => PropertyKey::OnHover,
            Self::Click => PropertyKey::OnClick,
        }
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct BridgeEvent {
    pub event_type: String,
    pub node_idx: usize,
    pub id: Option<String>,
    pub action: Option<String>,
    pub name: Option<String>,
    pub value: Option<String>,
}

impl BridgeEvent {
    /// Stable JSON shape used by the V8 dispatcher:
    /// { type, nodeIdx, id, action, name, value }.
    pub fn to_json(&self) -> String {
        format!(
            "{{\"type\":\"{}\",\"nodeIdx\":{},\"id\":{},\"action\":{},\"name\":{},\"value\":{}}}",
            escape_json(&self.event_type),
            self.node_idx,
            json_option(self.id.as_deref()),
            json_option(self.action.as_deref()),
            json_option(self.name.as_deref()),
            json_option(self.value.as_deref()),
        )
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct FrameCommit {
    pub dirty: DirtyFlag,
    pub changed_signals: Vec<u32>,
    pub changed_nodes: Vec<usize>,
    pub layout_generation: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RuntimeError {
    InvalidNode(usize),
    InvalidNodeKind(usize),
    InvalidSignalName(String),
    InvalidSignalValue(u32),
    InvalidSignalIndex(u32),
    InvalidPropertyValue(PropertyKey),
    MissingTextMetrics(usize),
    InvalidLegacyId(String),
    InvalidSgbin(String),
    Layout(String),
    InvalidConstraints,
}

impl From<LayoutError> for RuntimeError {
    fn from(value: LayoutError) -> Self {
        Self::Layout(format!("{value:?}"))
    }
}
impl From<SgbinParseError> for RuntimeError {
    fn from(value: SgbinParseError) -> Self {
        Self::InvalidSgbin(format!("{value:?}"))
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct NodeInfo {
    pub node_idx: usize,
    pub id: Option<String>,
    pub name: Option<String>,
    pub tag_name: String,
}

#[derive(Clone, Debug)]
struct NodeRuntimeInfo {
    id: Option<String>,
    name: Option<String>,
    action: Option<String>,
    on_click: Option<String>,
    on_hover: Option<String>,
    kind: NodeKind,
    payload: Option<String>,
    legacy_attributes: Vec<(String, String)>,
    parent: Option<usize>,
    depth: usize,
    condition_signals: BTreeMap<String, u32>,
    z_index: f32,
    display: Option<String>,
}

#[derive(Clone, Debug)]
enum Mutation {
    SetSignal { index: u32, value: RuntimeValue },
    SetText { node_idx: usize, value: String },
    SetValue { node_idx: usize, value: String },
    SetProperty { node_idx: usize, key: PropertyKey, value: PropertyValue },
    ToggleClass { node_idx: Option<usize>, id: String, class_name: String, force: Option<bool> },
}

pub struct RuntimeState {
    /// Immutable base model used for node identity and event metadata.
    resolved: ResolvedDocument,
    /// Immutable SGBIN bytes. Runtime updates never write into this buffer.
    base_sgbin: Vec<u8>,
    signals: Vec<SignalSlot>,
    signal_names: BTreeMap<String, u32>,
    signal_dirty: Vec<DirtyFlag>,
    signal_nodes: Vec<Vec<usize>>,
    signal_transform: Vec<bool>,
    dynamic_patches: DynamicPatchTable,
    hit_test_transforms: Vec<AffineTransform>,
    legacy_id_map: LegacyIdMap,
    class_state_map: ClassStateMap,
    legacy_attribute_map: BTreeMap<(String, String), Vec<usize>>,
    nodes: Vec<NodeRuntimeInfo>,
    constraints: Constraints,
    layout: LayoutResult,
    absolute_boxes: Vec<LayoutBox>,
    layout_generation: u64,
    paint_generation: u64,
    pending: VecDeque<Mutation>,
    events: VecDeque<BridgeEvent>,
    hovered_node: Option<usize>,
    dirty: DirtyFlag,
}

impl RuntimeState {
    pub fn from_converted(
        page: ConvertedPage,
        constraints: Constraints,
    ) -> Result<Self, RuntimeError> {
        Self::new(
            page.resolved,
            page.sgbin,
            page.signal_names,
            page.legacy_id_map,
            page.class_state_map,
            constraints,
        )
    }

    pub fn from_native(
        parsed: ParsedDocument,
        constraints: Constraints,
    ) -> Result<Self, RuntimeError> {
        let bytes = write_sgbin(&parsed.document)
            .map_err(|error| RuntimeError::InvalidSgbin(format!("{error:?}")))?;
        let legacy_id_map = collect_id_map(&parsed.document);
        Self::new(
            parsed.document,
            bytes,
            parsed.signal_names,
            legacy_id_map,
            ClassStateMap::default(),
            constraints,
        )
    }

    pub fn new(
        resolved: ResolvedDocument,
        base_sgbin: Vec<u8>,
        signal_names: BTreeMap<String, u32>,
        legacy_id_map: LegacyIdMap,
        class_state_map: ClassStateMap,
        constraints: Constraints,
    ) -> Result<Self, RuntimeError> {
        resolved.validate().map_err(|error|
            RuntimeError::InvalidSgbin(format!("invalid resolved document: {error:?}")))?;
        if constraints.min_w > constraints.max_w || constraints.min_h > constraints.max_h {
            return Err(RuntimeError::InvalidConstraints);
        }
        let view = SceneGraphView::parse_zero_copy(&base_sgbin)?;
        if view.nodes().len() != count_nodes(&resolved) ||
            view.signals().len() != resolved.signals.len() {
            return Err(RuntimeError::InvalidSgbin(
                "SGBIN node/signal counts do not match the resolved scene".into(),
            ));
        }

        for (id, index) in &legacy_id_map {
            let node = resolved_node_at(&resolved, *index as usize);
            if node.and_then(|node| node.id.as_deref()) != Some(id.as_str()) {
                return Err(RuntimeError::InvalidLegacyId(id.clone()));
            }
        }
        for index in signal_names.values() {
            if *index as usize >= resolved.signals.len() {
                return Err(RuntimeError::InvalidSignalIndex(*index));
            }
        }
        for binding in &class_state_map.bindings {
            let signal = resolved.signals.get(binding.signal_index as usize)
                .ok_or(RuntimeError::InvalidSignalIndex(binding.signal_index))?;
            if signal.kind != SignalKind::Bool {
                return Err(RuntimeError::InvalidSignalValue(binding.signal_index));
            }
            if let Some(id) = &binding.legacy_node_id {
                if !legacy_id_map.contains_key(id) {
                    return Err(RuntimeError::InvalidLegacyId(id.clone()));
                }
            }
        }
        for binding in &class_state_map.bindings {
            let Some(signal) = resolved.signals.get(binding.signal_index as usize) else {
                return Err(RuntimeError::InvalidSignalIndex(binding.signal_index));
            };
            if signal.kind != SignalKind::Bool {
                return Err(RuntimeError::InvalidSignalValue(binding.signal_index));
            }
            if let Some(id) = &binding.legacy_node_id {
                if !legacy_id_map.contains_key(id) {
                    return Err(RuntimeError::InvalidLegacyId(id.clone()));
                }
            }
        }

        let nodes = build_node_runtime_info(&resolved);
        let mut legacy_attribute_map: BTreeMap<(String, String), Vec<usize>> = BTreeMap::new();
        for (node_idx, node) in resolved_nodes(&resolved).into_iter().enumerate() {
            for property in &node.props {
                if property.key == PropertyKey::LegacyAttribute {
                    if let PropertyValue::String(encoded) = &property.value {
                        if let Some((name, value)) = encoded.split_once('=') {
                            legacy_attribute_map
                                .entry((name.to_owned(), value.to_owned()))
                                .or_default()
                                .push(node_idx);
                        }
                    }
                }
            }
        }

        let mut signal_slots: Vec<SignalSlot> = resolved.signals.iter().cloned()
            .map(|signal| SignalSlot { name: None, signal }).collect();
        for (name, index) in &signal_names {
            if let Some(slot) = signal_slots.get_mut(*index as usize) {
                slot.name = Some(name.clone());
            }
        }
        let (signal_dirty, signal_nodes) = build_signal_dependencies(&resolved);
        let signal_transform = build_transform_signal_dependencies(&resolved);
        let initial_layout = compute_layout_with_overrides(
            &view, &[], &[], constraints,
        )?;
        let absolute_boxes = absolute_layout_boxes(&initial_layout, &nodes);
        let dynamic_patches = DynamicPatchTable::default();
        let hit_test_transforms = build_hit_test_transforms(
            &resolved, &nodes, &absolute_boxes, &dynamic_patches, &signal_slots,
        );

        Ok(Self {
            resolved,
            base_sgbin,
            signals: signal_slots,
            signal_names,
            signal_dirty,
            signal_nodes,
            signal_transform,
            dynamic_patches,
            hit_test_transforms,
            legacy_id_map,
            class_state_map,
            legacy_attribute_map,
            nodes,
            constraints,
            layout: initial_layout,
            absolute_boxes,
            layout_generation: 0,
            paint_generation: 0,
            pending: VecDeque::new(),
            events: VecDeque::new(),
            hovered_node: None,
            dirty: DirtyFlag::Clean,
        })
    }

    pub fn legacy_id_map(&self) -> &LegacyIdMap { &self.legacy_id_map }
    pub fn class_state_map(&self) -> &ClassStateMap { &self.class_state_map }
    pub fn signals(&self) -> &[SignalSlot] { &self.signals }
    pub fn dynamic_patches(&self) -> &DynamicPatchTable { &self.dynamic_patches }
    pub fn layout_result(&self) -> &LayoutResult { &self.layout }
    pub fn dirty_flag(&self) -> DirtyFlag { self.dirty }
    pub fn layout_generation(&self) -> u64 { self.layout_generation }
    /// Monotonic generation for any committed change that can affect paint.
    pub fn paint_generation(&self) -> u64 { self.paint_generation }

    /// Build a paint stream from the committed effective scene.
    ///
    /// The SGBIN base remains immutable. Dynamic text, property and class
    /// patches are applied to a temporary document, while current signal
    /// slots are copied into its signal table. The already committed layout
    /// is reused, so compositor-only updates do not trigger another layout.
    /// Materialize the committed runtime state as a detached ResolvedDocument.
    ///
    /// The SGBIN baseline remains immutable. Dynamic text, value/property and
    /// class patches are applied to a temporary tree in preorder; current
    /// SignalSlot values replace their baseline signal records. The returned
    /// document is safe to consume from accessibility, Autofill and DevTools
    /// projections without constructing a Blink DOM.
    pub fn effective_document(&self) -> Result<ResolvedDocument, RuntimeError> {
        fn apply_patches(
            node: &mut SceneNode,
            patches: &DynamicPatchTable,
            next_index: &mut usize,
        ) {
            let node_index = *next_index;
            *next_index += 1;

            if let Some(patch) = patches.get(node_index) {
                if let Some(text) = &patch.text {
                    node.payload = Some(text.clone());
                }
                for (key, value) in &patch.properties {
                    node.set_property(Property::literal(*key, value.clone()));
                }

                if !patch.classes.is_empty() {
                    let mut class_names = BTreeSet::<String>::new();
                    let mut class_property_index = None;
                    for (property_index, property) in node.props.iter().enumerate() {
                        if property.key != PropertyKey::LegacyAttribute {
                            continue;
                        }
                        if let PropertyValue::String(attribute) = &property.value {
                            if let Some(value) = attribute.strip_prefix("class=") {
                                class_property_index = Some(property_index);
                                class_names.extend(
                                    value.split_whitespace().map(str::to_owned),
                                );
                                break;
                            }
                        }
                    }
                    for (class_name, enabled) in &patch.classes {
                        if *enabled {
                            class_names.insert(class_name.clone());
                        } else {
                            class_names.remove(class_name);
                        }
                    }
                    let attribute = PropertyValue::String(format!(
                        "class={}",
                        class_names.into_iter().collect::<Vec<_>>().join(" "),
                    ));
                    if let Some(property_index) = class_property_index {
                        node.props[property_index].value = attribute;
                    } else if let PropertyValue::String(value) = attribute {
                        node.set_property(Property::literal(
                            PropertyKey::LegacyAttribute,
                            PropertyValue::String(value),
                        ));
                    }
                }
            }

            for child in &mut node.children {
                apply_patches(child, patches, next_index);
            }
        }

        let mut effective = self.resolved.clone();
        let mut next_index = 0usize;
        apply_patches(
            &mut effective.root,
            &self.dynamic_patches,
            &mut next_index,
        );

        if effective.signals.len() != self.signals.len() {
            return Err(RuntimeError::InvalidSgbin(
                "runtime signal table no longer matches the resolved scene".into(),
            ));
        }
        for (document_signal, runtime_signal) in
            effective.signals.iter_mut().zip(self.signals.iter())
        {
            *document_signal = runtime_signal.signal.clone();
        }
        effective
            .validate()
            .map_err(|error| RuntimeError::InvalidSgbin(format!("{error:?}")))?;
        Ok(effective)
    }

    pub fn emit_paint_stream(&self) -> Result<PaintStream, RuntimeError> {
        fn apply_patches(
            node: &mut SceneNode,
            patches: &DynamicPatchTable,
            next_index: &mut usize,
        ) {
            let node_index = *next_index;
            *next_index += 1;

            if let Some(patch) = patches.get(node_index) {
                if let Some(text) = &patch.text {
                    node.payload = Some(text.clone());
                }
                for (key, value) in &patch.properties {
                    node.set_property(Property::literal(*key, value.clone()));
                }

                if !patch.classes.is_empty() {
                    let mut class_names = BTreeSet::<String>::new();
                    let mut class_property_index = None;
                    for (property_index, property) in node.props.iter().enumerate() {
                        if property.key != PropertyKey::LegacyAttribute {
                            continue;
                        }
                        if let PropertyValue::String(attribute) = &property.value {
                            if let Some(value) = attribute.strip_prefix("class=") {
                                class_property_index = Some(property_index);
                                class_names.extend(
                                    value.split_whitespace().map(str::to_owned),
                                );
                                break;
                            }
                        }
                    }
                    for (class_name, enabled) in &patch.classes {
                        if *enabled {
                            class_names.insert(class_name.clone());
                        } else {
                            class_names.remove(class_name);
                        }
                    }
                    let attribute = PropertyValue::String(format!(
                        "class={}",
                        class_names.into_iter().collect::<Vec<_>>().join(" "),
                    ));
                    if let Some(property_index) = class_property_index {
                        node.props[property_index].value = attribute;
                    } else if let PropertyValue::String(value) = attribute {
                        node.set_property(Property::literal(
                            PropertyKey::LegacyAttribute,
                            PropertyValue::String(value),
                        ));
                    }
                }
            }

            for child in &mut node.children {
                apply_patches(child, patches, next_index);
            }
        }

        let mut effective = self.resolved.clone();
        let mut next_index = 0usize;
        apply_patches(
            &mut effective.root,
            &self.dynamic_patches,
            &mut next_index,
        );

        if effective.signals.len() != self.signals.len() {
            return Err(RuntimeError::InvalidSgbin(
                "runtime signal table no longer matches the resolved scene".into(),
            ));
        }
        for (document_signal, runtime_signal) in
            effective.signals.iter_mut().zip(self.signals.iter())
        {
            *document_signal = runtime_signal.signal.clone();
        }

        let effective_sgbin = write_sgbin(&effective)
            .map_err(|error| RuntimeError::InvalidSgbin(format!("{error:?}")))?;
        let view = SceneGraphView::parse_zero_copy(&effective_sgbin)?;
        let mut stream = PaintStream::with_capacity(
            view.nodes().len().saturating_mul(3),
            effective_sgbin.len() / 4,
        );
        emit_paint_ops(&view, &self.layout, &mut stream)
            .map_err(|error| RuntimeError::InvalidSgbin(format!(
                "effective-scene paint emission failed: {error:?}"
            )))?;
        Ok(stream)
    }

    pub fn get_signal(&self, name: &str) -> Option<RuntimeValue> {
        let index = *self.signal_names.get(name)?;
        self.signals.get(index as usize).map(SignalSlot::value)
    }

    pub fn get_box(&self, id: &str) -> Option<LayoutBox> {
        let index = *self.legacy_id_map.get(id)? as usize;
        self.absolute_boxes.get(index).copied()
    }

    pub fn get_box_for_node(&self, node_idx: usize) -> Option<LayoutBox> {
        self.absolute_boxes.get(node_idx).copied()
    }

    pub fn resolve_id(&self, id: &str) -> Option<usize> {
        self.legacy_id_map.get(id).map(|index| *index as usize)
    }

    /// Resolve a legacy attribute only when it identifies exactly one scene
    /// node. Ambiguous names (for example radio groups) are deliberately not
    /// guessed; callers must retain Blink's ordinary event path for them.
    pub fn resolve_unique_legacy_attribute(&self, name: &str, value: &str) -> Option<usize> {
        let nodes = self.legacy_attribute_map.get(&(name.to_owned(), value.to_owned()))?;
        (nodes.len() == 1).then_some(nodes[0])
    }

    pub fn get_node_info(&self, node_idx: usize) -> Option<NodeInfo> {
        let node = self.nodes.get(node_idx)?;
        let tag_name = node.legacy_attributes.iter()
            .find_map(|(name, value)| (name == "tagName").then_some(value.clone()))
            .unwrap_or_else(|| node.kind.source_name().to_owned());
        Some(NodeInfo {
            node_idx,
            id: node.id.clone(),
            name: node.name.clone(),
            tag_name,
        })
    }

    pub fn get_text(&self, node_idx: usize) -> Option<&str> {
        self.dynamic_patches.get(node_idx).and_then(|patch| patch.text.as_deref())
            .or_else(|| self.nodes.get(node_idx).and_then(|node| node.payload.as_deref()))
    }

    pub fn get_value(&self, node_idx: usize) -> Option<String> {
        if let Some(value) = self.dynamic_patches.get(node_idx).and_then(|patch| patch.value.as_ref()) {
            return Some(value.clone());
        }
        self.nodes.get(node_idx)?.legacy_attributes.iter()
            .find_map(|(name, value)| (name == "value").then_some(value.clone()))
    }

    pub fn get_attribute(&self, node_idx: usize, name: &str) -> Option<String> {
        let node = self.nodes.get(node_idx)?;
        if name == "id" { return node.id.clone(); }
        if name == "name" { return node.name.clone(); }
        node.legacy_attributes.iter().find_map(|(key, value)|
            (key == name).then_some(value.clone()))
    }

    pub fn get_property(&self, node_idx: usize, key: PropertyKey) -> Option<&PropertyValue> {
        self.dynamic_patches.get(node_idx).and_then(|patch| patch.properties.get(&key))
            .or_else(|| resolved_node_at(&self.resolved, node_idx)
                .and_then(|node| node.props.iter().rev().find(|property| property.key == key))
                .map(|property| &property.value))
    }

    pub fn get_property_value(&self, node_idx: usize, key: PropertyKey) -> Option<RuntimeValue> {
        if let Some(value) = self.dynamic_patches.get(node_idx)
            .and_then(|patch| patch.properties.get(&key)) {
            return property_to_runtime_value(value, &self.resolved);
        }
        let node = resolved_node_at(&self.resolved, node_idx)?;
        let property = node.props.iter().rev().find(|property| property.key == key)?;
        match property.binding {
            BindingMode::Signal(index) => {
                let signal = self.signals.get(index as usize)?;
                if signal.signal.kind == SignalKind::Bool && signal.signal.current_value == 0.0 {
                    return None;
                }
                if signal.signal.kind == SignalKind::F32 || signal.signal.kind == SignalKind::String {
                    return Some(signal.value());
                }
                property_to_runtime_value(&property.value, &self.resolved)
            }
            BindingMode::Literal | BindingMode::Token =>
                property_to_runtime_value(&property.value, &self.resolved),
        }
    }

    pub fn has_class(&self, node_idx: usize, class_name: &str) -> bool {
        if let Some(value) = self.dynamic_patches.get(node_idx)
            .and_then(|patch| patch.classes.get(class_name)) {
            return *value;
        }
        let Some(node) = self.nodes.get(node_idx) else { return false; };
        if let Some(signal) = node.condition_signals.get(&format!("class:{class_name}")) {
            return self.signals.get(*signal as usize)
                .is_some_and(|slot| slot.signal.kind == SignalKind::Bool && slot.signal.current_value != 0.0);
        }
        node.legacy_attributes.iter().find_map(|(name, value)|
            (name == "class").then_some(value.split_whitespace().any(|entry| entry == class_name)))
            .unwrap_or(false)
    }

    pub fn find_legacy_attribute_values(&self, name: &str) -> Vec<usize> {
        let mut result = BTreeSet::new();
        for ((attribute, _), nodes) in &self.legacy_attribute_map {
            if attribute == name { result.extend(nodes.iter().copied()); }
        }
        result.into_iter().collect()
    }

    pub fn find_legacy_attribute(&self, name: &str, value: &str) -> &[usize] {
        self.legacy_attribute_map.get(&(name.to_owned(), value.to_owned()))
            .map(Vec::as_slice).unwrap_or(&[])
    }



    pub fn queue_set_signal(
        &mut self,
        name: impl Into<String>,
        value: RuntimeValue,
    ) -> Result<(), RuntimeError> {
        let name = name.into();
        let index = *self.signal_names.get(&name)
            .ok_or_else(|| RuntimeError::InvalidSignalName(name.clone()))?;
        validate_signal_value(&self.signals[index as usize].signal, &value, index)?;
        self.pending.push_back(Mutation::SetSignal { index, value });
        Ok(())
    }

    pub fn queue_set_text(&mut self, node_idx: usize, value: impl Into<String>) -> Result<(), RuntimeError> {
        self.ensure_node(node_idx)?;
        self.pending.push_back(Mutation::SetText { node_idx, value: value.into() });
        Ok(())
    }

    pub fn queue_set_value(&mut self, node_idx: usize, value: impl Into<String>) -> Result<(), RuntimeError> {
        self.ensure_node(node_idx)?;
        self.pending.push_back(Mutation::SetValue { node_idx, value: value.into() });
        Ok(())
    }

    pub fn queue_set_property(
        &mut self,
        node_idx: usize,
        key: PropertyKey,
        value: PropertyValue,
    ) -> Result<(), RuntimeError> {
        self.ensure_node(node_idx)?;
        validate_runtime_property(key, &value)?;
        self.pending.push_back(Mutation::SetProperty { node_idx, key, value });
        Ok(())
    }

    pub fn queue_toggle_class(
        &mut self,
        id: impl Into<String>,
        class_name: impl Into<String>,
        force: Option<bool>,
    ) {
        let id = id.into();
        let node_idx = self.legacy_id_map.get(&id).map(|index| *index as usize);
        self.pending.push_back(Mutation::ToggleClass {
            node_idx, id, class_name: class_name.into(), force,
        });
    }

    pub fn queue_toggle_class_for_node(
        &mut self,
        node_idx: usize,
        class_name: impl Into<String>,
        force: Option<bool>,
    ) -> Result<(), RuntimeError> {
        self.ensure_node(node_idx)?;
        let id = self.nodes[node_idx].id.clone().unwrap_or_default();
        self.pending.push_back(Mutation::ToggleClass {
            node_idx: Some(node_idx), id, class_name: class_name.into(), force,
        });
        Ok(())
    }

    /// Commit all mutations collected during one JavaScript microtask turn.
    /// The text measurer must be Blink's current text shaping/layout service;
    /// returning None for a changed text node aborts instead of using stale
    /// intrinsic dimensions. Layout is recomputed at most once per batch.
    pub fn commit_microtask_batch<F>(
        &mut self,
        mut measure_text: F,
    ) -> Result<FrameCommit, RuntimeError>
    where
        F: FnMut(usize, &str) -> Option<(f32, f32)>,
    {
        // Preflight every text mutation before applying any mutation. A missing
        // Blink shaping result leaves the entire microtask batch queued.
        let mut measured_text = VecDeque::new();
        for mutation in &self.pending {
            if let Mutation::SetText { node_idx, value } = mutation {
                let metrics = measure_text(*node_idx, value)
                    .ok_or(RuntimeError::MissingTextMetrics(*node_idx))?;
                if !metrics.0.is_finite() || !metrics.1.is_finite() ||
                    metrics.0 < 0.0 || metrics.1 < 0.0 {
                    return Err(RuntimeError::InvalidPropertyValue(PropertyKey::IntrinsicWidth));
                }
                measured_text.push_back((*node_idx, metrics));
            }
        }

        // Preserve the queued transaction until the one layout recomputation
        // succeeds. Invalid geometry must not partially commit its other patches.
        let pending_before = self.pending.clone();
        let signals_before = self.signals.clone();
        let patches_before = self.dynamic_patches.clone();

        let mut commit = FrameCommit::default();
        let mut changed_signals = BTreeSet::new();
        let mut changed_nodes = BTreeSet::new();
        let mut next_dirty = DirtyFlag::Clean;
        let mut transform_changed = false;

        let apply_result = (|| -> Result<(), RuntimeError> {
            while let Some(mutation) = self.pending.pop_front() {
                match mutation {
                Mutation::SetSignal { index, value } => {
                    let slot = self.signals.get_mut(index as usize)
                        .ok_or(RuntimeError::InvalidSignalIndex(index))?;
                    slot.set(value, index)?;
                    changed_signals.insert(index);
                    if self.signal_transform.get(index as usize).copied().unwrap_or(false) {
                        transform_changed = true;
                    }
                    next_dirty.merge(self.signal_dirty[index as usize]);
                }
                Mutation::SetText { node_idx, value } => {
                    self.ensure_node(node_idx)?;
                    let _ = &value;
                    let metrics = measured_text.pop_front()
                        .filter(|(measured_node, _)| *measured_node == node_idx)
                        .map(|(_, size)| size)
                        .ok_or(RuntimeError::MissingTextMetrics(node_idx))?;
                    let patch = self.dynamic_patches.for_node_mut(node_idx);
                    patch.text = Some(value);
                    patch.properties.insert(PropertyKey::IntrinsicWidth, PropertyValue::F32(metrics.0));
                    patch.properties.insert(PropertyKey::IntrinsicHeight, PropertyValue::F32(metrics.1));
                    changed_nodes.insert(node_idx);
                    next_dirty.merge(DirtyFlag::LayoutRequired);
                }
                Mutation::SetValue { node_idx, value } => {
                    self.ensure_node(node_idx)?;
                    self.dynamic_patches.for_node_mut(node_idx).value = Some(value);
                    changed_nodes.insert(node_idx);
                    next_dirty.merge(DirtyFlag::CompositorOnly);
                }
                Mutation::SetProperty { node_idx, key, value } => {
                    self.ensure_node(node_idx)?;
                    self.dynamic_patches.for_node_mut(node_idx).properties.insert(key, value);
                    changed_nodes.insert(node_idx);
                    if is_transform_property(key) {
                        transform_changed = true;
                    }
                    next_dirty.merge(classify_property(key));
                }
                Mutation::ToggleClass { node_idx, id, class_name, force } => {
                    let target = node_idx.or_else(|| self.legacy_id_map.get(&id).map(|index| *index as usize));
                    let class_signal = target.and_then(|index| self.nodes.get(index))
                        .and_then(|node| node.condition_signals.get(&format!("class:{class_name}")).copied());
                    let matching: Vec<ClassStateBinding> = self.class_state_map.bindings.iter()
                        .filter(|binding| binding.class_name == class_name &&
                            (class_signal == Some(binding.signal_index) ||
                             target.is_some_and(|target| self.signal_nodes
                                .get(binding.signal_index as usize)
                                .is_some_and(|nodes| nodes.contains(&target))) ||
                             (binding.legacy_node_id.as_deref() == Some(id.as_str()) && !id.is_empty()) ||
                             (binding.legacy_node_id.is_none() && target.is_none())))
                        .cloned().collect();

                    if let Some(target) = target {
                        let bound_signal_value = matching.iter().find_map(|binding|
                            self.signals.get(binding.signal_index as usize)
                                .filter(|slot| slot.signal.kind == SignalKind::Bool)
                                .map(|slot| slot.signal.current_value != 0.0));
                        let enabled_now = bound_signal_value
                            .or_else(|| class_signal.and_then(|index| self.signals.get(index as usize))
                                .map(|slot| slot.signal.current_value != 0.0))
                            .or_else(|| self.dynamic_patches.get(target)
                                .and_then(|patch| patch.classes.get(&class_name)).copied())
                            .unwrap_or_else(|| self.nodes[target].legacy_attributes.iter()
                                .find_map(|(name, value)| (name == "class")
                                    .then_some(value.split_whitespace().any(|entry| entry == class_name)))
                                .unwrap_or(false));
                        let enabled = force.unwrap_or(!enabled_now);
                        self.dynamic_patches.for_node_mut(target).classes.insert(class_name.clone(), enabled);
                        changed_nodes.insert(target);
                    }

                    if matching.is_empty() {
                        // A class not represented in ClassStateMap can affect
                        // arbitrary selector/layout rules, so it always deopts
                        // to a full layout invalidation.
                        next_dirty.merge(DirtyFlag::LayoutRequired);
                    }
                    for binding in matching {
                        let slot = self.signals.get_mut(binding.signal_index as usize)
                            .ok_or(RuntimeError::InvalidSignalIndex(binding.signal_index))?;
                        if slot.signal.kind != SignalKind::Bool {
                            return Err(RuntimeError::InvalidSignalValue(binding.signal_index));
                        }
                        let current = slot.signal.current_value != 0.0;
                        let enabled = force.unwrap_or(!current);
                        slot.signal.current_value = if enabled { 1.0 } else { 0.0 };
                        changed_signals.insert(binding.signal_index);
                        if self.signal_transform.get(binding.signal_index as usize).copied().unwrap_or(false) {
                            transform_changed = true;
                        }
                        next_dirty.merge(self.signal_dirty[binding.signal_index as usize]);
                    }
                }
                }
            }
            Ok(())
        })();

        if let Err(error) = apply_result {
            self.pending = pending_before;
            self.signals = signals_before;
            self.dynamic_patches = patches_before;
            return Err(error);
        }

        if next_dirty.requires_layout() {
            if let Err(error) = self.recompute_layout() {
                self.pending = pending_before;
                self.signals = signals_before;
                self.dynamic_patches = patches_before;
                return Err(error);
            }
        } else if transform_changed {
            // Refresh only input transforms; LayoutResult/generation are unchanged.
            self.rebuild_hit_test_transforms();
        }
        for index in &changed_signals {
            if let Some(slot) = self.signals.get(*index as usize) {
                if let Some(name) = &slot.name {
                    let value = match slot.value() {
                        RuntimeValue::Bool(value) => value.to_string(),
                        RuntimeValue::F32(value) => value.to_string(),
                        RuntimeValue::String(value) => value,
                    };
                    self.events.push_back(BridgeEvent {
                        event_type: "signal".into(),
                        node_idx: usize::MAX,
                        id: None,
                        action: None,
                        name: Some(name.clone()),
                        value: Some(value),
                    });
                }
            }
        }
        self.dirty.merge(next_dirty);
        if next_dirty != DirtyFlag::Clean {
            self.paint_generation = self.paint_generation.saturating_add(1);
        }
        commit.dirty = next_dirty;
        commit.changed_signals = changed_signals.into_iter().collect();
        commit.changed_nodes = changed_nodes.into_iter().collect();
        commit.layout_generation = self.layout_generation;
        Ok(commit)
    }

    /// Recompute exactly once after a batch whose dirty flag requires layout.
    pub fn recompute_layout(&mut self) -> Result<(), RuntimeError> {
        let view = SceneGraphView::parse_zero_copy(&self.base_sgbin)?;
        let mut property_overrides = self.dynamic_patches.layout_overrides();
        // The scene is stored in preorder. Compute each node's exclusive
        // subtree end once, then hide descendants in O(number of affected nodes).
        let subtree_ends = preorder_subtree_ends(&self.nodes);
        let mut hidden_until = 0usize;
        for (parent_idx, patch) in self.dynamic_patches.iter() {
            if patch.text.is_none() || parent_idx < hidden_until { continue; }
            let end = subtree_ends.get(parent_idx).copied()
                .ok_or(RuntimeError::InvalidNode(parent_idx))?;
            for child_idx in parent_idx + 1..end {
                property_overrides.push((
                    child_idx,
                    PropertyKey::Display,
                    PropertyValue::String("none".into()),
                ));
            }
            hidden_until = end;
        }
        let signal_overrides: Vec<(u32, f32)> = self.signals.iter().enumerate()
            .filter_map(|(index, slot)| {
                let base_value = self.resolved.signals.get(index)?.current_value;
                (slot.signal.current_value != base_value)
                    .then_some((index as u32, slot.signal.current_value))
            }).collect();
        self.layout = compute_layout_with_overrides(
            &view, &property_overrides, &signal_overrides, self.constraints,
        )?;
        self.absolute_boxes = absolute_layout_boxes(&self.layout, &self.nodes);
        self.rebuild_hit_test_transforms();
        self.layout_generation = self.layout_generation.saturating_add(1);
        Ok(())
    }

    /// Update the viewport constraints without retaining stale geometry.
    /// A size change performs exactly one layout pass and invalidates paint;
    /// identical constraints are a no-op.
    pub fn update_constraints(
        &mut self,
        constraints: Constraints,
    ) -> Result<bool, RuntimeError> {
        if ![
            constraints.min_w,
            constraints.max_w,
            constraints.min_h,
            constraints.max_h,
        ].iter().all(|value| value.is_finite() && *value >= 0.0) ||
            constraints.min_w > constraints.max_w ||
            constraints.min_h > constraints.max_h {
            return Err(RuntimeError::InvalidConstraints);
        }
        if constraints == self.constraints {
            return Ok(false);
        }

        let previous = self.constraints;
        self.constraints = constraints;
        if let Err(error) = self.recompute_layout() {
            self.constraints = previous;
            return Err(error);
        }

        self.dirty.merge(DirtyFlag::LayoutRequired);
        self.paint_generation = self.paint_generation.saturating_add(1);
        Ok(true)
    }

    pub fn clear_dirty(&mut self) -> DirtyFlag {
        let current = self.dirty;
        self.dirty = DirtyFlag::Clean;
        current
    }

    pub fn dispatch_pointer_event(&mut self, x: f32, y: f32, kind: PointerEventKind) -> Option<usize> {
        if !x.is_finite() || !y.is_finite() { return None; }
        let previous_hover = self.hovered_node;
        let hit_target = if kind == PointerEventKind::Leave { None } else { self.hit_test(x, y) };
        if matches!(kind, PointerEventKind::Move | PointerEventKind::Enter | PointerEventKind::Leave) {
            if let Some(previous) = previous_hover {
                if Some(previous) != hit_target {
                    if let Some(signal) = self.nodes[previous].condition_signals.get("hover").copied() {
                        self.pending.push_back(Mutation::SetSignal {
                            index: signal, value: RuntimeValue::Bool(false),
                        });
                    }
                    if kind == PointerEventKind::Move {
                        self.events.push_back(BridgeEvent {
                            event_type: "pointerleave".into(),
                            node_idx: previous,
                            id: self.nodes[previous].id.clone(),
                            action: None,
                            name: self.nodes[previous].name.clone(),
                            value: Some(format!("{x},{y}")),
                        });
                    }
                }
            }
            if let Some(current) = hit_target {
                if Some(current) != previous_hover {
                    if let Some(signal) = self.nodes[current].condition_signals.get("hover").copied() {
                        self.pending.push_back(Mutation::SetSignal {
                            index: signal, value: RuntimeValue::Bool(true),
                        });
                    }
                    if kind == PointerEventKind::Move {
                        self.events.push_back(BridgeEvent {
                            event_type: "pointerenter".into(),
                            node_idx: current,
                            id: self.nodes[current].id.clone(),
                            action: None,
                            name: self.nodes[current].name.clone(),
                            value: Some(format!("{x},{y}")),
                        });
                    }
                }
            }
            self.hovered_node = hit_target;
        }

        let target = if kind == PointerEventKind::Leave { previous_hover } else { hit_target };
        let Some(hit_node_idx) = target else { return None; };
        // Bubble to the nearest scene node carrying the requested handler. The
        // target's ID/name are retained even when the action lives on an
        // interaction wrapper inserted by the HTML converter.
        let mut action_owner = Some(hit_node_idx);
        let mut action = None;
        while let Some(index) = action_owner {
            let node = &self.nodes[index];
            action = match kind {
                PointerEventKind::Click => node.on_click.as_ref().or(node.action.as_ref()),
                _ => node.on_hover.as_ref(),
            };
            if action.is_some() { break; }
            action_owner = node.parent;
        }
        let target_node = &self.nodes[hit_node_idx];
        self.events.push_back(BridgeEvent {
            event_type: kind.event_name().into(),
            node_idx: hit_node_idx,
            id: target_node.id.clone().or_else(|| {
                action_owner.and_then(|owner| self.nodes[owner].id.clone())
            }),
            action: action.cloned(),
            name: target_node.name.clone(),
            value: Some(format!("{x},{y}")),
        });
        Some(hit_node_idx)
    }

    pub fn dispatch_input_event(&mut self, node_idx: usize, new_value: impl Into<String>) -> Result<(), RuntimeError> {
        self.dispatch_value_event(node_idx, new_value.into(), "input")
    }

    /// Queue Autofill values as one prevalidated microtask batch.
    ///
    /// Every target must be an input primitive before any event is queued. The
    /// caller commits the batch through commit_microtask_batch(), after which
    /// values are visible through DynamicPatchTable and input events are
    /// delivered to the existing JS bridge queue.
    pub fn validate_autofill_targets(
        &self,
        node_indices: &[u32],
    ) -> Result<(), RuntimeError> {
        for node_idx in node_indices {
            self.ensure_node_kind(*node_idx as usize, &[NodeKind::Input])?;
        }
        Ok(())
    }

    pub fn apply_autofill_batch(
        &mut self,
        patches: &[(u32, String)],
    ) -> Result<(), RuntimeError> {
        let node_indices = patches.iter().map(|(node_idx, _)| *node_idx).collect::<Vec<_>>();
        self.validate_autofill_targets(&node_indices)?;
        for (node_idx, value) in patches {
            self.dispatch_input_event(*node_idx as usize, value.clone())?;
        }
        Ok(())
    }

    /// Queue translated text payloads without changing scene structure.
    /// The caller must commit with fresh shaped metrics before the frame paints.
    pub fn queue_text_batch(
        &mut self,
        patches: &[(u32, String)],
    ) -> Result<(), RuntimeError> {
        for (node_idx, _) in patches {
            self.ensure_node_kind(
                *node_idx as usize,
                &[NodeKind::Text, NodeKind::Run, NodeKind::Prose],
            )?;
        }
        for (node_idx, value) in patches {
            self.queue_set_text(*node_idx as usize, value.clone())?;
        }
        Ok(())
    }

    pub fn dispatch_change_event(&mut self, node_idx: usize, new_value: impl Into<String>) -> Result<(), RuntimeError> {
        self.dispatch_value_event(node_idx, new_value.into(), "change")
    }

    fn dispatch_value_event(&mut self, node_idx: usize, value: String, event_type: &str) -> Result<(), RuntimeError> {
        self.ensure_node(node_idx)?;
        self.pending.push_back(Mutation::SetValue {
            node_idx,
            value: value.clone(),
        });
        let node = &self.nodes[node_idx];
        self.events.push_back(BridgeEvent {
            event_type: event_type.into(),
            node_idx,
            id: node.id.clone(),
            action: None,
            name: node.name.clone(),
            value: Some(value),
        });
        Ok(())
    }

    pub fn dispatch_submit(&mut self, node_idx: usize) -> Result<(), RuntimeError> {
        self.ensure_node_kind(node_idx, &[NodeKind::Form])?;
        let node = &self.nodes[node_idx];
        self.events.push_back(BridgeEvent {
            event_type: "submit".into(),
            node_idx,
            id: node.id.clone(),
            action: node.action.clone(),
            name: node.name.clone(),
            value: None,
        });
        Ok(())
    }

    pub fn drain_events(&mut self) -> Vec<BridgeEvent> {
        self.events.drain(..).collect()
    }

    pub fn drain_events_json(&mut self) -> String {
        let events = self.drain_events();
        format!("[{}]", events.iter().map(BridgeEvent::to_json).collect::<Vec<_>>().join(","))
    }

    fn hit_test(&self, x: f32, y: f32) -> Option<usize> {
        let mut best: Option<(usize, f32, usize)> = None;
        for (index, rect) in self.absolute_boxes.iter().enumerate() {
            if !is_visible_node(&self.nodes, &self.dynamic_patches, index) {
                continue;
            }
            let Some((local_x, local_y)) = self.hit_test_transforms.get(index)
                .and_then(|transform| transform.inverse_point(x, y)) else {
                continue;
            };
            if rect.width <= 0.0 || rect.height <= 0.0 ||
                local_x < rect.x || local_y < rect.y ||
                local_x > rect.x + rect.width || local_y > rect.y + rect.height {
                continue;
            }
            let z_index = self.dynamic_patches.get(index)
                .and_then(|patch| patch.properties.get(&PropertyKey::Z))
                .and_then(|value| match value { PropertyValue::F32(value) => Some(*value), _ => None })
                .unwrap_or(self.nodes[index].z_index);
            let candidate = (index, z_index, self.nodes[index].depth);
            let replace = best.map(|current| {
                candidate.1 > current.1 ||
                    (candidate.1 == current.1 && candidate.2 > current.2) ||
                    (candidate.1 == current.1 && candidate.2 == current.2 && candidate.0 > current.0)
            }).unwrap_or(true);
            if replace { best = Some(candidate); }
        }
        best.map(|(index, _, _)| index)
    }

    fn rebuild_hit_test_transforms(&mut self) {
        self.hit_test_transforms = build_hit_test_transforms(
            &self.resolved, &self.nodes, &self.absolute_boxes,
            &self.dynamic_patches, &self.signals,
        );
    }

    fn ensure_node(&self, node_idx: usize) -> Result<(), RuntimeError> {
        if node_idx >= self.nodes.len() { return Err(RuntimeError::InvalidNode(node_idx)); }
        Ok(())
    }

    fn ensure_node_kind(&self, node_idx: usize, allowed: &[NodeKind]) -> Result<(), RuntimeError> {
        self.ensure_node(node_idx)?;
        if !allowed.contains(&self.nodes[node_idx].kind) {
            return Err(RuntimeError::InvalidNodeKind(node_idx));
        }
        Ok(())
    }
}

fn collect_id_map(document: &ResolvedDocument) -> LegacyIdMap {
    let mut map = BTreeMap::new();
    for (index, node) in resolved_nodes(document).into_iter().enumerate() {
        if let Some(id) = &node.id {
            map.insert(id.clone(), index as u32);
        }
    }
    map
}

fn count_nodes(document: &ResolvedDocument) -> usize {
    let mut count = 0usize;
    let mut stack = vec![&document.root];
    while let Some(node) = stack.pop() {
        count += 1;
        stack.extend(node.children.iter());
    }
    count
}

fn preorder_subtree_ends(nodes: &[NodeRuntimeInfo]) -> Vec<usize> {
    let mut ends = vec![nodes.len(); nodes.len()];
    let mut ancestors: Vec<usize> = Vec::new();
    for index in 0..nodes.len() {
        while let Some(&ancestor) = ancestors.last() {
            if nodes[index].depth <= nodes[ancestor].depth {
                ends[ancestor] = index;
                ancestors.pop();
            } else {
                break;
            }
        }
        ancestors.push(index);
    }
    while let Some(ancestor) = ancestors.pop() {
        ends[ancestor] = nodes.len();
    }
    ends
}

fn property_to_runtime_value(
    value: &PropertyValue,
    document: &ResolvedDocument,
) -> Option<RuntimeValue> {
    match value {
        PropertyValue::F32(value) => Some(RuntimeValue::F32(*value)),
        PropertyValue::Rgba(value) => Some(RuntimeValue::String(format!("#{value:08x}"))),
        PropertyValue::DimPair(a, b) => Some(RuntimeValue::String(format!("{a},{b}"))),
        PropertyValue::String(value) => Some(RuntimeValue::String(value.clone())),
        PropertyValue::TokenRef(index) => {
            let token = document.theme.get(*index as usize)?;
            property_to_runtime_value(&token.value, document)
        }
    }
}

fn resolved_node_at(document: &ResolvedDocument, node_idx: usize) -> Option<&crate::SceneNode> {
    let mut pending = vec![&document.root];
    let mut index = 0usize;
    while let Some(node) = pending.pop() {
        if index == node_idx { return Some(node); }
        index += 1;
        for child in node.children.iter().rev() { pending.push(child); }
    }
    None
}

fn resolved_nodes(document: &ResolvedDocument) -> Vec<&crate::SceneNode> {
    let mut result = Vec::new();
    let mut stack = vec![&document.root];
    while let Some(node) = stack.pop() {
        result.push(node);
        for child in node.children.iter().rev() { stack.push(child); }
    }
    result
}

fn build_node_runtime_info(document: &ResolvedDocument) -> Vec<NodeRuntimeInfo> {
    let mut result = Vec::with_capacity(count_nodes(document));
    let mut pending = vec![(&document.root, None, 0usize)];
    while let Some((node, parent, depth)) = pending.pop() {
        let index = result.len();
        let get_string = |key| node.props.iter().find_map(|property| {
            if property.key == key {
                if let PropertyValue::String(value) = &property.value { return Some(value.clone()); }
            }
            None
        });
        let z_index = node.props.iter().find_map(|property| {
            if property.key == PropertyKey::Z {
                if let PropertyValue::F32(value) = &property.value { return Some(*value); }
            }
            None
        }).unwrap_or(0.0);
        let mut condition_signals = BTreeMap::new();
        let mut legacy_attributes = Vec::new();
        for property in &node.props {
            if property.key == PropertyKey::LegacyAttribute {
                if let PropertyValue::String(encoded) = &property.value {
                    if let Some((name, value)) = encoded.split_once('=') {
                        legacy_attributes.push((name.to_owned(), value.to_owned()));
                    }
                }
            }
            if property.key == PropertyKey::Condition {
                if let (PropertyValue::String(value), BindingMode::Literal) = (&property.value, property.binding) {
                    if let Some((index, label)) = value.split_once(':') {
                        if let Ok(index) = index.parse::<u32>() {
                            condition_signals.insert(label.to_owned(), index);
                        }
                    }
                }
            }
        }
        result.push(NodeRuntimeInfo {
            id: node.id.clone(),
            name: get_string(PropertyKey::Name),
            action: get_string(PropertyKey::Action),
            on_click: get_string(PropertyKey::OnClick),
            on_hover: get_string(PropertyKey::OnHover),
            kind: node.kind,
            payload: node.payload.clone(),
            legacy_attributes,
            parent,
            depth,
            condition_signals,
            z_index,
            display: get_string(PropertyKey::Display),
        });
        for child in node.children.iter().rev() {
            pending.push((child, Some(index), depth + 1));
        }
    }
    result
}

fn build_signal_dependencies(document: &ResolvedDocument) -> (Vec<DirtyFlag>, Vec<Vec<usize>>) {
    let mut dirty = vec![DirtyFlag::Clean; document.signals.len()];
    let mut signal_nodes = vec![Vec::new(); document.signals.len()];
    for (node_idx, node) in resolved_nodes(document).into_iter().enumerate() {
        for property in &node.props {
            if let BindingMode::Signal(index) = property.binding {
                if let Some(slot) = dirty.get_mut(index as usize) {
                    slot.merge(classify_property(property.key));
                }
                if let Some(nodes) = signal_nodes.get_mut(index as usize) {
                    if !nodes.contains(&node_idx) { nodes.push(node_idx); }
                }
            }
        }
    }
    (dirty, signal_nodes)
}

fn classify_property(key: PropertyKey) -> DirtyFlag {
    match key {
        PropertyKey::Opacity | PropertyKey::Z |
        PropertyKey::TranslateX | PropertyKey::TranslateY |
        PropertyKey::Rotate | PropertyKey::Scale |
        PropertyKey::Background | PropertyKey::Color | PropertyKey::Blend |
        PropertyKey::Radius | PropertyKey::Shadow | PropertyKey::BackdropBlur |
        PropertyKey::Clip => DirtyFlag::CompositorOnly,
        _ => DirtyFlag::LayoutRequired,
    }
}

fn is_transform_property(key: PropertyKey) -> bool {
    matches!(key, PropertyKey::TranslateX | PropertyKey::TranslateY |
        PropertyKey::Rotate | PropertyKey::Scale)
}

fn build_transform_signal_dependencies(document: &ResolvedDocument) -> Vec<bool> {
    let mut dependencies = vec![false; document.signals.len()];
    for node in resolved_nodes(document) {
        for property in &node.props {
            if is_transform_property(property.key) {
                if let BindingMode::Signal(index) = property.binding {
                    if let Some(dependency) = dependencies.get_mut(index as usize) {
                        *dependency = true;
                    }
                }
            }
        }
    }
    dependencies
}

fn transform_property_number(
    document: &ResolvedDocument,
    node: &crate::SceneNode,
    node_idx: usize,
    key: PropertyKey,
    patches: &DynamicPatchTable,
    signals: &[SignalSlot],
    default: f32,
) -> f32 {
    if let Some(value) = patches.get(node_idx).and_then(|patch| patch.properties.get(&key)) {
        return numeric_property_value(value, document).unwrap_or(default);
    }

    let Some(property) = node.props.iter().rev().find(|property| property.key == key) else {
        return default;
    };
    match property.binding {
        BindingMode::Signal(index) => signals.get(index as usize)
            .map(|slot| slot.signal.current_value)
            .filter(|value| value.is_finite())
            .unwrap_or(default),
        BindingMode::Literal | BindingMode::Token =>
            numeric_property_value(&property.value, document).unwrap_or(default),
    }
}

fn numeric_property_value(value: &PropertyValue, document: &ResolvedDocument) -> Option<f32> {
    match value {
        PropertyValue::F32(value) if value.is_finite() => Some(*value),
        PropertyValue::TokenRef(index) => match &document.theme.get(*index as usize)?.value {
            PropertyValue::F32(value) if value.is_finite() => Some(*value),
            _ => None,
        },
        _ => None,
    }
}

fn build_hit_test_transforms(
    document: &ResolvedDocument,
    nodes: &[NodeRuntimeInfo],
    boxes: &[LayoutBox],
    patches: &DynamicPatchTable,
    signals: &[SignalSlot],
) -> Vec<AffineTransform> {
    let source_nodes = resolved_nodes(document);
    let mut result = vec![AffineTransform::IDENTITY; nodes.len()];
    for index in 0..nodes.len().min(source_nodes.len()).min(boxes.len()) {
        let source = source_nodes[index];
        let bounds = boxes[index];
        let local = AffineTransform::around_box(
            bounds,
            transform_property_number(document, source, index, PropertyKey::TranslateX,
                patches, signals, 0.0),
            transform_property_number(document, source, index, PropertyKey::TranslateY,
                patches, signals, 0.0),
            transform_property_number(document, source, index, PropertyKey::Rotate,
                patches, signals, 0.0),
            transform_property_number(document, source, index, PropertyKey::Scale,
                patches, signals, 1.0),
        );
        let parent = nodes[index].parent
            .and_then(|parent| result.get(parent).copied())
            .unwrap_or(AffineTransform::IDENTITY);
        result[index] = parent.multiply(local);
    }
    result
}

fn validate_signal_value(signal: &Signal, value: &RuntimeValue, index: u32) -> Result<(), RuntimeError> {
    match (signal.kind, value) {
        (SignalKind::Bool, RuntimeValue::Bool(_)) => Ok(()),
        (SignalKind::F32, RuntimeValue::F32(value)) if value.is_finite() => Ok(()),
        (SignalKind::String, RuntimeValue::String(_)) => Ok(()),
        _ => Err(RuntimeError::InvalidSignalValue(index)),
    }
}

fn validate_runtime_property(key: PropertyKey, value: &PropertyValue) -> Result<(), RuntimeError> {
    let valid = match value {
        PropertyValue::F32(number) => {
            number.is_finite() && !matches!(key,
                PropertyKey::Background | PropertyKey::Color |
                PropertyKey::Name | PropertyKey::Placeholder | PropertyKey::Alt |
                PropertyKey::Action | PropertyKey::OnClick | PropertyKey::OnHover |
                PropertyKey::Display | PropertyKey::Direction | PropertyKey::Pack |
                PropertyKey::Align | PropertyKey::Anchor | PropertyKey::Fit |
                PropertyKey::InputKind | PropertyKey::FormMethod | PropertyKey::Blend |
                PropertyKey::Role | PropertyKey::TextAs | PropertyKey::PathData |
                PropertyKey::GridColumns | PropertyKey::GridRows |
                PropertyKey::Border | PropertyKey::Shadow | PropertyKey::Clip)
                && (key != PropertyKey::Opacity || (0.0..=1.0).contains(number))
        }
        PropertyValue::Rgba(_) =>
            matches!(key, PropertyKey::Background | PropertyKey::Color),
        PropertyValue::DimPair(a, b) =>
            a.is_finite() && b.is_finite() &&
                matches!(key, PropertyKey::Pad | PropertyKey::Offset | PropertyKey::View),
        PropertyValue::String(value) => match key {
            PropertyKey::Display =>
                matches!(value.as_str(), "none" | "block" | "row" | "col" | "flex" | "grid"),
            PropertyKey::Direction => matches!(value.as_str(), "row" | "col"),
            PropertyKey::Pack => matches!(value.as_str(), "start" | "center" | "end" | "between" | "around" | "evenly"),
            PropertyKey::Align => matches!(value.as_str(), "start" | "center" | "end" | "stretch" | "baseline" |
                "top_left" | "top_center" | "top_right" | "center_left" | "center_right" |
                "bottom_left" | "bottom_center" | "bottom_right"),
            PropertyKey::Anchor => matches!(value.as_str(), "top_left" | "top_right" | "bottom_left" | "bottom_right" | "center"),
            PropertyKey::Fit => matches!(value.as_str(), "cover" | "contain" | "fill"),
            PropertyKey::InputKind => matches!(value.as_str(), "text" | "email" | "password" | "number" | "checkbox"),
            PropertyKey::FormMethod => matches!(value.as_str(), "get" | "post"),
            PropertyKey::Blend => matches!(value.as_str(), "normal" | "multiply" | "screen"),
            PropertyKey::Pad | PropertyKey::Offset | PropertyKey::GridColumns | PropertyKey::GridRows |
            PropertyKey::Name | PropertyKey::Placeholder | PropertyKey::Alt | PropertyKey::Action |
            PropertyKey::OnClick | PropertyKey::OnHover | PropertyKey::Role | PropertyKey::TextAs |
            PropertyKey::PathData | PropertyKey::Border | PropertyKey::Shadow | PropertyKey::Clip |
            PropertyKey::FontWeight | PropertyKey::TextAlign => true,
            _ => false,
        },
        PropertyValue::TokenRef(_) => matches!(key, PropertyKey::Background | PropertyKey::Color |
            PropertyKey::Gap | PropertyKey::Pad | PropertyKey::Radius | PropertyKey::FontSize),
    };
    if valid { Ok(()) } else { Err(RuntimeError::InvalidPropertyValue(key)) }
}

fn absolute_layout_boxes(layout: &LayoutResult, nodes: &[NodeRuntimeInfo]) -> Vec<LayoutBox> {
    let mut result = vec![LayoutBox {
        node_index: 0, x: 0.0, y: 0.0, width: 0.0, height: 0.0,
    }; layout.boxes.len()];
    for (index, local) in layout.boxes.iter().enumerate() {
        let (parent_x, parent_y) = nodes.get(index).and_then(|node| node.parent)
            .and_then(|parent| result.get(parent))
            .map(|parent| (parent.x, parent.y)).unwrap_or((0.0, 0.0));
        result[index] = LayoutBox {
            node_index: index,
            x: parent_x + local.x,
            y: parent_y + local.y,
            width: local.width,
            height: local.height,
        };
    }
    result
}

fn is_visible_node(nodes: &[NodeRuntimeInfo], patches: &DynamicPatchTable, node_idx: usize) -> bool {
    let mut current = Some(node_idx);
    while let Some(index) = current {
        let Some(node) = nodes.get(index) else { return false; };
        let display = patches.get(index).and_then(|patch| patch.properties.get(&PropertyKey::Display))
            .and_then(|value| match value { PropertyValue::String(value) => Some(value.as_str()), _ => None })
            .or(node.display.as_deref());
        if display == Some("none") { return false; }
        current = node.parent;
    }
    true
}

fn json_option(value: Option<&str>) -> String {
    value.map(|value| format!("\"{}\"", escape_json(value))).unwrap_or_else(|| "null".into())
}

fn escape_json(value: &str) -> String {
    let mut output = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '"' => output.push_str("\\\""),
            '\\' => output.push_str("\\\\"),
            '\n' => output.push_str("\\n"),
            '\r' => output.push_str("\\r"),
            '\t' => output.push_str("\\t"),
            ch if ch < '\u{20}' => output.push_str(&format!("\\u{:04x}", ch as u32)),
            ch => output.push(ch),
        }
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::parse;
    use crate::{EasingFunction, Property, SceneNode};

    fn document_with_signal(key: PropertyKey, signal: Signal) -> ResolvedDocument {
        let mut root = SceneNode::new(NodeKind::Box);
        root.id = Some("root".into());
        root.props.push(Property {
            key,
            value: match signal.kind {
                SignalKind::Bool => PropertyValue::F32(signal.current_value),
                SignalKind::F32 => PropertyValue::F32(signal.current_value),
                SignalKind::String => PropertyValue::String(signal.string_value.clone().unwrap_or_default()),
            },
            binding: BindingMode::Signal(0),
        });
        ResolvedDocument { root, theme: Vec::new(), signals: vec![signal] }
    }

    fn signal(kind: SignalKind, current: f32) -> Signal {
        Signal {
            kind, easing: EasingFunction::Linear, source_signal: 0, params: [0.0; 3],
            current_value: current, string_value: None,
        }
    }

    fn runtime(document: ResolvedDocument, names: &[(&str, u32)], constraints: Constraints) -> RuntimeState {
        let bytes = write_sgbin(&document).expect("SGBIN");
        let names = names.iter().map(|(name, index)| ((*name).to_owned(), *index)).collect();
        RuntimeState::new(document, bytes, names, LegacyIdMap::new(), ClassStateMap::default(), constraints)
            .expect("runtime")
    }

    #[test]
    fn viewport_constraint_changes_recompute_once_and_invalidate_paint() {
        let mut root = SceneNode::new(NodeKind::Box);
        root.set_property(Property::literal(
            PropertyKey::Width, PropertyValue::F32(80.0),
        ));
        root.set_property(Property::literal(
            PropertyKey::Height, PropertyValue::F32(40.0),
        ));
        let mut state = runtime(
            ResolvedDocument::new(root),
            &[],
            Constraints::new(0.0, 100.0, 0.0, 60.0).expect("initial constraints"),
        );
        let initial_layout_generation = state.layout_generation();
        let initial_paint_generation = state.paint_generation();

        let changed = state.update_constraints(
            Constraints::new(0.0, 200.0, 0.0, 120.0).expect("resized constraints"),
        ).expect("resize constraints");
        assert!(changed);
        assert_eq!(state.layout_generation(), initial_layout_generation + 1);
        assert_eq!(state.paint_generation(), initial_paint_generation + 1);
        assert_eq!(state.dirty_flag(), DirtyFlag::LayoutRequired);

        assert!(!state.update_constraints(
            Constraints::new(0.0, 200.0, 0.0, 120.0).expect("same constraints"),
        ).expect("unchanged constraints"));
        assert_eq!(state.layout_generation(), initial_layout_generation + 1);
        assert_eq!(state.paint_generation(), initial_paint_generation + 1);
    }

    #[test]
    fn paint_stream_uses_committed_property_patches_without_mutating_base() {
        let mut root = SceneNode::new(NodeKind::Box);
        root.set_property(Property::literal(
            PropertyKey::Width, PropertyValue::F32(100.0),
        ));
        root.set_property(Property::literal(
            PropertyKey::Height, PropertyValue::F32(60.0),
        ));
        root.set_property(Property::literal(
            PropertyKey::Background, PropertyValue::Rgba(0x0000ffff),
        ));
        let mut state = runtime(
            ResolvedDocument::new(root),
            &[],
            Constraints::default(),
        );
        let immutable_base = state.base_sgbin.clone();

        state.queue_set_property(
            0,
            PropertyKey::Background,
            PropertyValue::Rgba(0xff0000ff),
        ).expect("queue property");
        state.commit_microtask_batch(|_| None).expect("commit");

        let stream = state.emit_paint_stream().expect("effective paint stream");
        assert!(stream.ops.iter().any(|op|
            op.opcode == crate::paint_emitter::PaintOpCode::DrawRect as u16 &&
            op.color == 0xff0000ff
        ));
        assert_eq!(state.base_sgbin, immutable_base);
    }

    #[test]
    fn paint_stream_uses_committed_text_patch() {
        let mut root = SceneNode::new(NodeKind::Text).with_payload("before");
        root.set_property(Property::literal(
            PropertyKey::FontSize, PropertyValue::F32(16.0),
        ));
        let mut state = runtime(
            ResolvedDocument::new(root),
            &[],
            Constraints::default(),
        );

        state.queue_set_text(0, "after").expect("queue text");
        state.commit_microtask_batch(|_, _| Some((40.0, 20.0)))
            .expect("commit text");
        let stream = state.emit_paint_stream().expect("effective paint stream");

        let payload = String::from_utf8_lossy(&stream.data);
        assert!(payload.contains("after"));
        assert!(!payload.contains("before"));
    }

    #[test]
    fn paint_stream_uses_committed_signal_values_and_advances_generation() {
        let opacity = signal(SignalKind::F32, 0.25);
        let mut root = SceneNode::new(NodeKind::Layer);
        root.set_property(Property::literal(
            PropertyKey::Width, PropertyValue::F32(100.0),
        ));
        root.set_property(Property::literal(
            PropertyKey::Height, PropertyValue::F32(60.0),
        ));
        root.props.push(Property {
            key: PropertyKey::Opacity,
            value: PropertyValue::F32(0.25),
            binding: BindingMode::Signal(0),
        });
        let document = ResolvedDocument {
            root,
            theme: Vec::new(),
            signals: vec![opacity],
        };
        let mut state = runtime(
            document,
            &[("opacity", 0)],
            Constraints::default(),
        );

        let initial_generation = state.paint_generation();
        let initial_stream = state.emit_paint_stream().expect("initial paint");
        let initial_layer = initial_stream.ops.iter()
            .find(|op| op.opcode == crate::paint_emitter::PaintOpCode::PushLayer as u16)
            .expect("root layer operation");
        assert!((initial_layer.values[1] - 0.25).abs() < 0.001);

        state.queue_set_signal("opacity", RuntimeValue::F32(0.75))
            .expect("queue signal");
        let commit = state.commit_microtask_batch(|_, _| None)
            .expect("commit compositor-only signal");
        assert_eq!(commit.dirty, DirtyFlag::CompositorOnly);
        assert_eq!(state.layout_generation(), commit.layout_generation);
        assert_eq!(state.paint_generation(), initial_generation + 1);

        let updated_stream = state.emit_paint_stream().expect("updated paint");
        let updated_layer = updated_stream.ops.iter()
            .find(|op| op.opcode == crate::paint_emitter::PaintOpCode::PushLayer as u16)
            .expect("updated root layer operation");
        assert!((updated_layer.values[1] - 0.75).abs() < 0.001);
    }

    #[test]
    fn hit_test_dispatches_action_from_layout_result() {
        let mut root = SceneNode::new(NodeKind::Box);
        root.id = Some("root".into());
        root.set_property(Property::literal(PropertyKey::Width, PropertyValue::F32(100.0)));
        root.set_property(Property::literal(PropertyKey::Height, PropertyValue::F32(60.0)));
        let mut button = SceneNode::new(NodeKind::Button);
        button.id = Some("save".into());
        button.payload = Some("Save".into());
        button.set_property(Property::literal(PropertyKey::Width, PropertyValue::F32(80.0)));
        button.set_property(Property::literal(PropertyKey::Height, PropertyValue::F32(32.0)));
        button.set_property(Property::literal(PropertyKey::Action, PropertyValue::String("save".into())));
        root.children.push(button);
        let document = ResolvedDocument::new(root);
        let mut state = runtime(document, &[], Constraints::default());
        let hit = state.dispatch_pointer_event(12.0, 10.0, PointerEventKind::Click);
        assert_eq!(hit, Some(1));
        let event = state.drain_events().pop().expect("event");
        assert_eq!(event.event_type, "click");
        assert_eq!(event.id.as_deref(), Some("save"));
        assert_eq!(event.action.as_deref(), Some("save"));
    }

    #[test]
    fn pointer_events_are_emitted_without_named_actions() {
        let mut root = SceneNode::new(NodeKind::Box);
        root.set_property(Property::literal(PropertyKey::Width, PropertyValue::F32(40.0)));
        root.set_property(Property::literal(PropertyKey::Height, PropertyValue::F32(30.0)));
        let mut button = SceneNode::new(NodeKind::Button);
        button.id = Some("plain".into());
        button.set_property(Property::literal(PropertyKey::Width, PropertyValue::F32(20.0)));
        button.set_property(Property::literal(PropertyKey::Height, PropertyValue::F32(20.0)));
        root.children.push(button);
        let mut state = runtime(ResolvedDocument::new(root), &[], Constraints::default());
        assert_eq!(state.dispatch_pointer_event(5.0, 5.0, PointerEventKind::Click), Some(1));
        let events = state.drain_events();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].action, None);
        assert_eq!(events[0].id.as_deref(), Some("plain"));
    }

    #[test]
    fn compositor_signal_skips_layout_and_layout_signal_recomputes_once() {
        let fade = signal(SignalKind::F32, 1.0);
        let mut root = SceneNode::new(NodeKind::Box);
        root.id = Some("root".into());
        root.set_property(Property::literal(PropertyKey::Width, PropertyValue::F32(100.0)));
        root.props.push(Property {
            key: PropertyKey::Opacity, value: PropertyValue::F32(1.0),
            binding: BindingMode::Signal(0),
        });
        let document = ResolvedDocument { root, theme: Vec::new(), signals: vec![fade] };
        let mut state = runtime(document, &[("fade", 0)], Constraints::default());
        let before = state.layout_generation();
        state.queue_set_signal("fade", RuntimeValue::F32(0.4)).expect("queue");
        let commit = state.commit_microtask_batch(|_, _| None).expect("commit");
        assert_eq!(commit.dirty, DirtyFlag::CompositorOnly);
        assert_eq!(state.layout_generation(), before);

        let mut root = SceneNode::new(NodeKind::Box);
        root.id = Some("root".into());
        root.props.push(Property {
            key: PropertyKey::Width, value: PropertyValue::F32(100.0),
            binding: BindingMode::Signal(0),
        });
        let document = ResolvedDocument { root, theme: Vec::new(), signals: vec![signal(SignalKind::F32, 100.0)] };
        let mut state = runtime(document, &[("width", 0)], Constraints::default());
        let before = state.layout_generation();
        state.queue_set_signal("width", RuntimeValue::F32(120.0)).expect("queue");
        let commit = state.commit_microtask_batch(|_, _| None).expect("commit");
        assert_eq!(commit.dirty, DirtyFlag::LayoutRequired);
        assert_eq!(state.layout_generation(), before + 1);
    }

    #[test]
    fn microtask_batch_coalesces_several_text_and_property_mutations() {
        let parsed = parse(r#"
            col(id: "root") {
                text(id: "label", intrinsic_w: 10px, intrinsic_h: 12px) "old"
            }
        "#).expect("parse");
        let mut state = RuntimeState::from_native(parsed, Constraints::default()).expect("runtime");
        let before = state.layout_generation();
        let index = *state.legacy_id_map().get("label").unwrap() as usize;
        state.queue_set_text(index, "first").expect("queue text");
        state.queue_set_text(index, "last").expect("queue text");
        state.queue_set_property(index, PropertyKey::Color, PropertyValue::Rgba(0xff0000ff)).expect("queue color");
        let commit = state.commit_microtask_batch(|_, text| Some((text.len() as f32 * 7.0, 12.0))).expect("commit");
        assert_eq!(commit.dirty, DirtyFlag::LayoutRequired);
        assert_eq!(state.layout_generation(), before + 1);
        assert_eq!(state.dynamic_patches().get(index).unwrap().text.as_deref(), Some("last"));
    }

    #[test]
    fn failed_layout_rolls_back_the_entire_microtask_batch() {
        let mut root = SceneNode::new(NodeKind::Grid);
        root.set_property(Property::literal(
            PropertyKey::Width, PropertyValue::F32(100.0),
        ));
        root.set_property(Property::literal(
            PropertyKey::Height, PropertyValue::F32(100.0),
        ));
        root.set_property(Property::literal(
            PropertyKey::GridColumns,
            PropertyValue::String("repeat(2, 1fr)".into()),
        ));
        let document = ResolvedDocument::new(root);
        let mut state = runtime(document, &[], Constraints::default());
        state.queue_set_property(
            0, PropertyKey::GridColumns, PropertyValue::String("auto".into()),
        ).expect("queue invalid grid override");
        let before_generation = state.layout_generation();
        assert!(state.commit_microtask_batch(|_, _| None).is_err());
        assert_eq!(state.layout_generation(), before_generation);
        assert!(state.dynamic_patches().get(0).is_none());
        assert_eq!(state.pending.len(), 1);
    }

    #[test]
    fn native_string_signals_remain_typed_in_runtime_without_sgbin_string_fields() {
        let parsed = parse(r#"
            state greeting: string = "hello";
            col(id: "root") {
                text(id: "label", intrinsic_w: 20px, intrinsic_h: 12px) "hello"
            }
        "#).expect("parse");
        let mut state = RuntimeState::from_native(parsed, Constraints::default()).expect("runtime");
        assert_eq!(state.get_signal("greeting"), Some(RuntimeValue::String("hello".into())));
        state.queue_set_signal("greeting", RuntimeValue::String("welcome".into())).expect("queue");
        state.commit_microtask_batch(|_, _| None).expect("commit");
        assert_eq!(state.get_signal("greeting"), Some(RuntimeValue::String("welcome".into())));
    }

    #[test]
    fn class_state_toggle_updates_its_signal_and_batches_layout() {
        let mut root = SceneNode::new(NodeKind::Box);
        root.id = Some("card".into());
        root.props.push(Property::literal(PropertyKey::Width, PropertyValue::F32(100.0)));
        root.props.push(Property {
            key: PropertyKey::Opacity, value: PropertyValue::F32(0.5),
            binding: BindingMode::Signal(0),
        });
        let document = ResolvedDocument { root, theme: Vec::new(), signals: vec![signal(SignalKind::Bool, 0.0)] };
        let classes = ClassStateMap { bindings: vec![ClassStateBinding {
            class_name: "expanded".into(), signal_index: 0, legacy_node_id: Some("card".into()),
        }] };
        let bytes = write_sgbin(&document).expect("SGBIN");
        let mut state = RuntimeState::new(
            document, bytes, BTreeMap::new(), BTreeMap::from([("card".into(), 0)]),
            classes, Constraints::default(),
        ).expect("runtime");
        state.queue_toggle_class("card", "expanded", Some(true));
        let commit = state.commit_microtask_batch(|_, _| None).expect("commit");
        assert_eq!(commit.dirty, DirtyFlag::CompositorOnly);
        assert_eq!(state.signals()[0].value(), RuntimeValue::Bool(true));
    }

    #[test]
    fn class_state_without_legacy_id_resolves_through_signal_node_binding() {
        let mut root = SceneNode::new(NodeKind::Box);
        root.props.push(Property {
            key: PropertyKey::Opacity,
            value: PropertyValue::F32(1.0),
            binding: BindingMode::Signal(0),
        });
        let document = ResolvedDocument {
            root,
            theme: Vec::new(),
            signals: vec![signal(SignalKind::Bool, 0.0)],
        };
        let classes = ClassStateMap {
            bindings: vec![ClassStateBinding {
                class_name: "active".into(),
                signal_index: 0,
                legacy_node_id: None,
            }],
        };
        let bytes = write_sgbin(&document).expect("SGBIN");
        let mut state = RuntimeState::new(
            document, bytes, BTreeMap::new(), BTreeMap::new(), classes,
            Constraints::default(),
        ).expect("runtime");
        state.queue_toggle_class_for_node(0, "active", None).expect("toggle");
        let commit = state.commit_microtask_batch(|_, _| None).expect("commit");
        assert_eq!(commit.dirty, DirtyFlag::CompositorOnly);
        assert_eq!(state.signals()[0].value(), RuntimeValue::Bool(true));
    }

    #[test]
    fn class_state_geometry_binding_requests_one_layout_pass() {
        let mut root = SceneNode::new(NodeKind::Box);
        root.id = Some("card".into());
        root.props.push(Property {
            key: PropertyKey::Width,
            value: PropertyValue::F32(100.0),
            binding: BindingMode::Signal(0),
        });
        root.set_property(Property::literal(PropertyKey::Height, PropertyValue::F32(40.0)));
        let document = ResolvedDocument {
            root,
            theme: Vec::new(),
            signals: vec![signal(SignalKind::Bool, 0.0)],
        };
        let classes = ClassStateMap {
            bindings: vec![ClassStateBinding {
                class_name: "expanded".into(),
                signal_index: 0,
                legacy_node_id: Some("card".into()),
            }],
        };
        let bytes = write_sgbin(&document).expect("SGBIN");
        let mut state = RuntimeState::new(
            document,
            bytes,
            BTreeMap::new(),
            BTreeMap::from([("card".into(), 0)]),
            classes,
            Constraints::default(),
        ).expect("runtime");
        let before = state.layout_generation();
        state.queue_toggle_class("card", "expanded", Some(true));
        let commit = state.commit_microtask_batch(|_, _| None).expect("commit");
        assert_eq!(commit.dirty, DirtyFlag::LayoutRequired);
        assert_eq!(state.layout_generation(), before + 1);
        assert!((state.layout_result().boxes[0].width - 100.0).abs() < 0.01);
    }

    #[test]
    fn missing_text_metrics_keeps_the_entire_batch_pending() {
        let mut root = SceneNode::new(NodeKind::Box);
        root.id = Some("root".into());
        root.set_property(Property::literal(PropertyKey::Width, PropertyValue::F32(80.0)));
        let document = ResolvedDocument {
            root,
            theme: Vec::new(),
            signals: vec![signal(SignalKind::F32, 1.0)],
        };
        let mut state = runtime(document, &[("fade", 0)], Constraints::default());
        state.queue_set_signal("fade", RuntimeValue::F32(0.25)).expect("queue signal");
        state.queue_set_text(0, "new content").expect("queue text");
        let before = state.layout_generation();
        assert_eq!(
            state.commit_microtask_batch(|_, _| None),
            Err(RuntimeError::MissingTextMetrics(0)),
        );
        assert_eq!(state.get_signal("fade"), Some(RuntimeValue::F32(1.0)));
        assert_eq!(state.layout_generation(), before);

        let commit = state.commit_microtask_batch(|_, text|
            Some((text.len() as f32 * 6.0, 14.0))
        ).expect("retry with Blink metrics");
        assert_eq!(commit.dirty, DirtyFlag::LayoutRequired);
        assert_eq!(state.get_signal("fade"), Some(RuntimeValue::F32(0.25)));
        assert_eq!(state.dynamic_patches().get(0).unwrap().text.as_deref(), Some("new content"));
        assert_eq!(state.layout_generation(), before + 1);
    }

    #[test]
    fn pointer_move_emits_enter_and_leave_on_hit_target_changes() {
        let mut root = SceneNode::new(NodeKind::Row);
        root.set_property(Property::literal(PropertyKey::Width, PropertyValue::F32(60.0)));
        root.set_property(Property::literal(PropertyKey::Height, PropertyValue::F32(24.0)));
        let mut first = SceneNode::new(NodeKind::Button);
        first.id = Some("first".into());
        first.set_property(Property::literal(PropertyKey::Width, PropertyValue::F32(20.0)));
        first.set_property(Property::literal(PropertyKey::Height, PropertyValue::F32(20.0)));
        let mut second = SceneNode::new(NodeKind::Button);
        second.id = Some("second".into());
        second.set_property(Property::literal(PropertyKey::Width, PropertyValue::F32(20.0)));
        second.set_property(Property::literal(PropertyKey::Height, PropertyValue::F32(20.0)));
        root.children.extend([first, second]);

        let mut state = runtime(ResolvedDocument::new(root), &[], Constraints::default());
        state.dispatch_pointer_event(5.0, 5.0, PointerEventKind::Move);
        state.dispatch_pointer_event(25.0, 5.0, PointerEventKind::Move);
        let events = state.drain_events();
        let types: Vec<&str> = events.iter().map(|event| event.event_type.as_str()).collect();
        assert!(types.contains(&"pointerenter"));
        assert!(types.contains(&"pointerleave"));
        assert!(types.iter().filter(|kind| **kind == "pointermove").count() == 2);
    }

    #[test]
    fn legacy_name_resolution_only_accepts_a_unique_control() {
        let mut root = SceneNode::new(NodeKind::Form);
        let mut first = SceneNode::new(NodeKind::Input);
        first.props.push(Property::literal(PropertyKey::LegacyAttribute,
            PropertyValue::String("name=account".into())));
        root.children.push(first);
        let mut state = runtime(ResolvedDocument::new(root), &[], Constraints::default());
        assert_eq!(state.resolve_unique_legacy_attribute("name", "account"), Some(1));

        let mut root = SceneNode::new(NodeKind::Form);
        for _ in 0..2 {
            let mut input = SceneNode::new(NodeKind::Input);
            input.props.push(Property::literal(PropertyKey::LegacyAttribute,
                PropertyValue::String("name=choice".into())));
            root.children.push(input);
        }
        let state = runtime(ResolvedDocument::new(root), &[], Constraints::default());
        assert_eq!(state.resolve_unique_legacy_attribute("name", "choice"), None);
    }

    #[test]
    fn input_and_submit_events_are_serialized_with_the_required_shape() {
        let mut root = SceneNode::new(NodeKind::Form);
        root.id = Some("form".into());
        let mut input = SceneNode::new(NodeKind::Input);
        input.id = Some("email".into());
        input.set_property(Property::literal(PropertyKey::Name, PropertyValue::String("email".into())));
        root.children.push(input);
        let document = ResolvedDocument::new(root);
        let mut state = runtime(document, &[], Constraints::default());
        state.dispatch_input_event(1, "a@example.test").expect("input");
        state.dispatch_submit(0).expect("submit");
        let commit = state.commit_microtask_batch(|_, _| None).expect("commit input value");
        assert_eq!(commit.dirty, DirtyFlag::CompositorOnly);
        assert_eq!(commit.changed_nodes, vec![1]);
        assert_eq!(state.dynamic_patches().get(1).unwrap().value.as_deref(), Some("a@example.test"));
        let json = state.drain_events_json();
        assert!(json.contains(r#""type":"input","nodeIdx":1,"id":"email","action":null,"name":"email","value":"a@example.test""#));
        assert!(json.contains(r#""type":"submit","nodeIdx":0,"id":"form""#));
    }

    #[test]
    fn display_none_is_layout_required_and_excluded_from_hit_testing() {
        let mut root = SceneNode::new(NodeKind::Row);
        root.set_property(Property::literal(PropertyKey::Width, PropertyValue::F32(100.0)));
        root.set_property(Property::literal(PropertyKey::Height, PropertyValue::F32(30.0)));
        let mut first = SceneNode::new(NodeKind::Button);
        first.id = Some("hidden".into());
        first.set_property(Property::literal(PropertyKey::Width, PropertyValue::F32(40.0)));
        first.set_property(Property::literal(PropertyKey::Height, PropertyValue::F32(20.0)));
        let mut second = SceneNode::new(NodeKind::Button);
        second.id = Some("visible".into());
        second.set_property(Property::literal(PropertyKey::Width, PropertyValue::F32(40.0)));
        second.set_property(Property::literal(PropertyKey::Height, PropertyValue::F32(20.0)));
        root.children.extend([first, second]);
        let mut state = runtime(ResolvedDocument::new(root), &[], Constraints::default());
        state.queue_set_property(1, PropertyKey::Display, PropertyValue::String("none".into())).expect("queue");
        let commit = state.commit_microtask_batch(|_, _| None).expect("commit");
        assert_eq!(commit.dirty, DirtyFlag::LayoutRequired);
        assert_eq!(state.dispatch_pointer_event(10.0, 5.0, PointerEventKind::Click), Some(2));
    }

    
    #[test]
    fn compositor_properties_do_not_invalidate_layout() {
        for key in [
            PropertyKey::Opacity, PropertyKey::Z,
            PropertyKey::TranslateX, PropertyKey::TranslateY,
            PropertyKey::Rotate, PropertyKey::Scale,
            PropertyKey::Background, PropertyKey::Color,
            PropertyKey::Blend, PropertyKey::Radius,
            PropertyKey::Shadow, PropertyKey::BackdropBlur, PropertyKey::Clip,
        ] {
            assert_eq!(classify_property(key), DirtyFlag::CompositorOnly, "{key:?}");
        }
        for key in [
            PropertyKey::Width, PropertyKey::Height, PropertyKey::MinWidth,
            PropertyKey::Gap, PropertyKey::Pad, PropertyKey::Display,
            PropertyKey::FontSize, PropertyKey::Lines,
        ] {
            assert_eq!(classify_property(key), DirtyFlag::LayoutRequired, "{key:?}");
        }
    }

    #[test]
    fn hit_test_bubbles_action_from_interaction_wrapper() {
        let mut wrapper = SceneNode::new(NodeKind::Interact);
        wrapper.set_property(Property::literal(
            PropertyKey::Width, PropertyValue::F32(40.0),
        ));
        wrapper.set_property(Property::literal(
            PropertyKey::Height, PropertyValue::F32(30.0),
        ));
        wrapper.set_property(Property::literal(
            PropertyKey::Action, PropertyValue::String("save".into()),
        ));
        let mut button = SceneNode::new(NodeKind::Button);
        button.id = Some("save-button".into());
        button.set_property(Property::literal(
            PropertyKey::Width, PropertyValue::F32(40.0),
        ));
        button.set_property(Property::literal(
            PropertyKey::Height, PropertyValue::F32(30.0),
        ));
        wrapper.children.push(button);

        let mut state = runtime(ResolvedDocument::new(wrapper), &[], Constraints::default());
        assert_eq!(state.dispatch_pointer_event(5.0, 5.0, PointerEventKind::Click), Some(1));
        let event = state.drain_events().pop().expect("click event");
        assert_eq!(event.id.as_deref(), Some("save-button"));
        assert_eq!(event.action.as_deref(), Some("save"));
    }


    #[test]
    fn compositor_transform_moves_hit_test_without_recomputing_layout() {
        let mut root = SceneNode::new(NodeKind::Col);
        root.set_property(Property::literal(PropertyKey::Width, PropertyValue::F32(100.0)));
        root.set_property(Property::literal(PropertyKey::Height, PropertyValue::F32(60.0)));
        let mut transform = SceneNode::new(NodeKind::Transform);
        let mut button = SceneNode::new(NodeKind::Button);
        button.id = Some("moving-button".into());
        button.set_property(Property::literal(PropertyKey::Width, PropertyValue::F32(20.0)));
        button.set_property(Property::literal(PropertyKey::Height, PropertyValue::F32(20.0)));
        transform.children.push(button);
        root.children.push(transform);

        let mut state = runtime(ResolvedDocument::new(root), &[], Constraints::default());
        let layout_generation = state.layout_generation();
        assert_eq!(state.hit_test(5.0, 5.0), Some(0));
        state.queue_set_property(1, PropertyKey::TranslateX, PropertyValue::F32(20.0))
            .expect("queue compositor transform");
        let commit = state.commit_microtask_batch(|_, _| None).expect("commit transform");

        assert_eq!(commit.dirty, DirtyFlag::CompositorOnly);
        assert_eq!(state.layout_generation(), layout_generation);
        assert_eq!(state.hit_test(5.0, 5.0), Some(0));
        assert_eq!(state.hit_test(25.0, 5.0), Some(2));
    }

}
