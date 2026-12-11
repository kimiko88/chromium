// Copyright 2026
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#![forbid(unsafe_code)]

//! Mutable SPA overlay over an immutable, borrowed SGBIN base.
//!
//! Slot allocation and patch-table mutation are O(1) expected. Layout builds
//! and validates the effective tree in O(N); it never modifies the base bytes.

use std::collections::{HashMap, HashSet};

use crate::layout::{
    compute_layout_nodes, Constraints, LayoutError, LayoutNode, LayoutProperty, LayoutResult,
    LayoutValue,
};
use crate::sgbin::{PropertyValueView, SceneGraphView};
use crate::{BindingMode, NodeKind, PropertyKey, PropertyValue, SceneNode, Signal};

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct OverlayId {
    pub slot: u32,
    pub generation: u32,
}
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum NodeRef {
    Base(usize),
    Overlay(OverlayId),
}

/// Runtime invalidation class. CompositorOnly changes do not require a new
/// layout pass; Layout changes must be remeasured before painting.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SceneInvalidation {
    None,
    CompositorOnly,
    Layout,
}

fn compositor_only_property(key: PropertyKey) -> bool {
    matches!(key,
        PropertyKey::Opacity | PropertyKey::Z |
        PropertyKey::TranslateX | PropertyKey::TranslateY |
        PropertyKey::Rotate | PropertyKey::Scale |
        PropertyKey::Background | PropertyKey::Color | PropertyKey::Blend |
        PropertyKey::Clip | PropertyKey::Radius |
        PropertyKey::Shadow | PropertyKey::BackdropBlur)
}

fn classify_node_update(old: &SceneNode, new: &SceneNode) -> SceneInvalidation {
    if old.kind != new.kind || old.id != new.id || old.payload != new.payload ||
        old.children.len() != new.children.len() {
        return SceneInvalidation::Layout;
    }
    let mut changed = false;
    for key in old.props.iter().map(|property| property.key)
        .chain(new.props.iter().map(|property| property.key)) {
        let before = old.props.iter().find(|property| property.key == key);
        let after = new.props.iter().find(|property| property.key == key);
        if before != after {
            changed = true;
            if !compositor_only_property(key) {
                return SceneInvalidation::Layout;
            }
        }
    }
    if changed { SceneInvalidation::CompositorOnly } else { SceneInvalidation::None }
}

#[derive(Clone, Debug, PartialEq)]
pub struct OverlayNode {
    /// A shallow node. Child links are stored separately as NodeRef values.
    pub node: SceneNode,
    pub children: Vec<NodeRef>,
}
impl OverlayNode {
    pub fn new(node: SceneNode, children: Vec<NodeRef>) -> Result<Self, HybridError> {
        if !node.children.is_empty() { return Err(HybridError::NestedOverlayChildren); }
        Ok(Self { node, children })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum PatchAction {
    Replace(OverlayId),
    Hide,
    /// The complete effective child order for this base node. Entries can
    /// interleave immutable base children and mutable overlay children.
    InsertChildren(Vec<NodeRef>),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum HybridError {
    BaseNodeOutOfRange(usize),
    StaleOverlayId(OverlayId),
    InvalidSignalIndex(u32),
    InvalidSignalValue(u32),
    InvalidThemeToken(u32),
    InvalidSignalKind,
    InvalidTree,
    OverlayIdSpaceExhausted,
    RootCannotBeHidden,
    NestedOverlayChildren,
    CycleOrRepeatedParent(NodeRef),
    Layout(LayoutError),
}
impl From<LayoutError> for HybridError {
    fn from(value: LayoutError) -> Self { Self::Layout(value) }
}

struct Slot<V> {
    generation: u32,
    value: Option<V>,
    retired: bool,
}
struct SlotMap<V> {
    slots: Vec<Slot<V>>,
    free: Vec<u32>,
}
impl<V> Default for SlotMap<V> {
    fn default() -> Self { Self { slots: Vec::new(), free: Vec::new() } }
}
impl<V> SlotMap<V> {
    fn insert(&mut self, value: V) -> Result<OverlayId, HybridError> {
        if let Some(index) = self.free.pop() {
            let slot = &mut self.slots[index as usize];
            if slot.retired || slot.value.is_some() {
                return Err(HybridError::OverlayIdSpaceExhausted);
            }
            slot.value = Some(value);
            Ok(OverlayId { slot: index, generation: slot.generation })
        } else {
            let index = u32::try_from(self.slots.len()).map_err(|_| HybridError::OverlayIdSpaceExhausted)?;
            self.slots.push(Slot { generation: 1, value: Some(value), retired: false });
            Ok(OverlayId { slot: index, generation: 1 })
        }
    }

    fn get(&self, id: OverlayId) -> Option<&V> {
        let slot = self.slots.get(id.slot as usize)?;
        if slot.generation != id.generation || slot.retired { return None; }
        slot.value.as_ref()
    }

    fn get_mut(&mut self, id: OverlayId) -> Option<&mut V> {
        let slot = self.slots.get_mut(id.slot as usize)?;
        if slot.generation != id.generation || slot.retired { return None; }
        slot.value.as_mut()
    }

    fn remove(&mut self, id: OverlayId) -> Option<V> {
        let slot = self.slots.get_mut(id.slot as usize)?;
        if slot.generation != id.generation || slot.retired { return None; }
        let value = slot.value.take()?;
        match slot.generation.checked_add(1) {
            Some(next) => {
                slot.generation = next;
                self.free.push(id.slot);
            }
            None => {
                // Exhausted slots are permanently retired, never wrapped.
                slot.retired = true;
            }
        }
        Some(value)
    }
}

/// A hybrid scene never writes to the original SGBIN buffer.
pub struct HybridScene<'a> {
    base: SceneGraphView<'a>,
    overlays: SlotMap<OverlayNode>,
    overlay_signals: Vec<Signal>,
    base_signal_overrides: HashMap<u32, f32>,
    patches: HashMap<usize, PatchAction>,
}
impl<'a> HybridScene<'a> {
    pub fn new(base: SceneGraphView<'a>) -> Self {
        Self {
            base, overlays: SlotMap::default(), overlay_signals: Vec::new(),
            base_signal_overrides: HashMap::new(), patches: HashMap::new(),
        }
    }

    pub fn base(&self) -> &SceneGraphView<'a> { &self.base }

    /// Append a runtime signal used by overlay properties. Indices are stable
    /// for the lifetime of this HybridScene.
    pub fn add_signal(&mut self, signal: Signal) -> Result<u32, HybridError> {
        if !signal.current_value.is_finite() || signal.params.iter().any(|value| !value.is_finite()) ||
            (signal.kind == crate::SignalKind::Bool &&
                signal.current_value != 0.0 && signal.current_value != 1.0) ||
            ((signal.kind == crate::SignalKind::String) != signal.string_value.is_some()) {
            return Err(HybridError::InvalidSignalValue(u32::MAX));
        }
        let index = u32::try_from(self.overlay_signals.len())
            .map_err(|_| HybridError::InvalidSignalValue(u32::MAX))?;
        self.overlay_signals.push(signal);
        Ok(index)
    }

    /// Update a signal stored in the immutable base SGBIN. Only the overlay
    /// value changes; the borrowed byte buffer and SignalTable stay untouched.
    pub fn set_signal_value(&mut self, index: u32, value: f32) -> Result<(), HybridError> {
        self.set_signal_value_with_invalidation(index, value).map(|_| ())
    }

    pub fn set_signal_value_with_invalidation(
        &mut self,
        index: u32,
        value: f32,
    ) -> Result<SceneInvalidation, HybridError> {
        if !value.is_finite() { return Err(HybridError::InvalidSignalValue(index)); }
        let signal = self.base.signals().get(index as usize)
            .ok_or(HybridError::InvalidSignalIndex(index))?;
        if signal.kind == 1 && value != 0.0 && value != 1.0 {
            return Err(HybridError::InvalidSignalValue(index));
        }
        if signal.kind == 3 { return Err(HybridError::InvalidSignalKind); }
        let mut found = false;
        let mut layout_change = false;
        for property in self.base.properties() {
            if matches!(&property.value,
                PropertyValueView::SignalRef(signal_index) if *signal_index == index) ||
                matches!(&property.value,
                    PropertyValueView::Conditional { signal: signal_index, .. } if *signal_index == index) {
                found = true;
                layout_change |= !compositor_only_property(property.key);
            }
        }
        self.base_signal_overrides.insert(index, value);
        Ok(if !found { SceneInvalidation::None }
            else if layout_change { SceneInvalidation::Layout }
            else { SceneInvalidation::CompositorOnly })
    }

    pub fn set_overlay_signal_value(&mut self, index: u32, value: f32) -> Result<(), HybridError> {
        self.set_overlay_signal_value_with_invalidation(index, value).map(|_| ())
    }

    pub fn set_overlay_signal_value_with_invalidation(
        &mut self,
        index: u32,
        value: f32,
    ) -> Result<SceneInvalidation, HybridError> {
        if !value.is_finite() { return Err(HybridError::InvalidSignalValue(index)); }
        let signal = self.overlay_signals.get_mut(index as usize)
            .ok_or(HybridError::InvalidSignalIndex(index))?;
        if signal.kind == crate::SignalKind::Bool && value != 0.0 && value != 1.0 {
            return Err(HybridError::InvalidSignalValue(index));
        }
        if signal.kind == crate::SignalKind::String { return Err(HybridError::InvalidSignalKind); }
        signal.current_value = value;
        let mut found = false;
        let mut layout_change = false;
        for slot in &self.overlays.slots {
            if let Some(node) = &slot.value {
                for property in &node.node.props {
                    if property.binding == BindingMode::Signal(index) {
                        found = true;
                        layout_change |= !compositor_only_property(property.key);
                    }
                }
            }
        }
        Ok(if !found { SceneInvalidation::None }
            else if layout_change { SceneInvalidation::Layout }
            else { SceneInvalidation::CompositorOnly })
    }

    fn base_signal_value(&self, index: u32) -> Result<f32, HybridError> {
        self.base_signal_overrides.get(&index).copied()
            .or_else(|| self.base.signals().get(index as usize).map(|signal| signal.current_value))
            .ok_or(HybridError::InvalidSignalIndex(index))
    }

    pub fn insert_overlay(
        &mut self,
        node: SceneNode,
        children: Vec<NodeRef>,
    ) -> Result<OverlayId, HybridError> {
        let overlay = OverlayNode::new(node, children)?;
        for child in &overlay.children { self.validate_ref(*child)?; }
        self.overlays.insert(overlay)
    }

    pub fn update_overlay(&mut self, id: OverlayId, node: SceneNode) -> Result<(), HybridError> {
        self.update_overlay_with_invalidation(id, node).map(|_| ())
    }

    pub fn update_overlay_with_invalidation(
        &mut self,
        id: OverlayId,
        node: SceneNode,
    ) -> Result<SceneInvalidation, HybridError> {
        if !node.children.is_empty() { return Err(HybridError::NestedOverlayChildren); }
        let overlay = self.overlays.get_mut(id).ok_or(HybridError::StaleOverlayId(id))?;
        let invalidation = classify_node_update(&overlay.node, &node);
        overlay.node = node;
        Ok(invalidation)
    }

    pub fn remove_overlay(&mut self, id: OverlayId) -> Result<OverlayNode, HybridError> {
        self.overlays.remove(id).ok_or(HybridError::StaleOverlayId(id))
    }

    pub fn set_patch(&mut self, base_index: usize, patch: PatchAction) -> Result<(), HybridError> {
        self.set_patch_with_invalidation(base_index, patch).map(|_| ())
    }

    pub fn set_patch_with_invalidation(
        &mut self,
        base_index: usize,
        patch: PatchAction,
    ) -> Result<SceneInvalidation, HybridError> {
        if self.base.node(base_index).is_none() {
            return Err(HybridError::BaseNodeOutOfRange(base_index));
        }
        match &patch {
            PatchAction::Replace(id) => { self.validate_ref(NodeRef::Overlay(*id))?; }
            PatchAction::Hide if base_index == 0 => return Err(HybridError::RootCannotBeHidden),
            PatchAction::Hide => {}
            PatchAction::InsertChildren(children) => {
                for child in children { self.validate_ref(*child)?; }
            }
        }
        self.patches.insert(base_index, patch);
        Ok(SceneInvalidation::Layout)
    }

    pub fn clear_patch(&mut self, base_index: usize) -> bool {
        self.patches.remove(&base_index).is_some()
    }

    pub fn overlay(&self, id: OverlayId) -> Result<&OverlayNode, HybridError> {
        self.overlays.get(id).ok_or(HybridError::StaleOverlayId(id))
    }

    fn validate_ref(&self, node: NodeRef) -> Result<(), HybridError> {
        match node {
            NodeRef::Base(index) if self.base.node(index).is_none() =>
                Err(HybridError::BaseNodeOutOfRange(index)),
            NodeRef::Overlay(id) if self.overlays.get(id).is_none() =>
                Err(HybridError::StaleOverlayId(id)),
            _ => Ok(()),
        }
    }

    fn effective_ref(&self, node: NodeRef) -> Result<Option<NodeRef>, HybridError> {
        match node {
            NodeRef::Base(index) => {
                if self.base.node(index).is_none() { return Err(HybridError::BaseNodeOutOfRange(index)); }
                match self.patches.get(&index) {
                    Some(PatchAction::Hide) => Ok(None),
                    Some(PatchAction::Replace(id)) => {
                        self.validate_ref(NodeRef::Overlay(*id))?;
                        Ok(Some(NodeRef::Overlay(*id)))
                    }
                    _ => Ok(Some(node)),
                }
            }
            NodeRef::Overlay(id) => {
                self.validate_ref(node)?;
                Ok(Some(NodeRef::Overlay(id)))
            }
        }
    }

    fn children_of(&self, effective: NodeRef) -> Result<Vec<NodeRef>, HybridError> {
        match effective {
            NodeRef::Overlay(id) => Ok(self.overlay(id)?.children.clone()),
            NodeRef::Base(index) => {
                if let Some(PatchAction::InsertChildren(children)) = self.patches.get(&index) {
                    for child in children { self.validate_ref(*child)?; }
                    return Ok(children.clone());
                }
                let node = self.base.node(index).ok_or(HybridError::BaseNodeOutOfRange(index))?;
                Ok(node.children.iter().copied().map(NodeRef::Base).collect())
            }
        }
    }

    fn base_layout_value<'b>(
        &'b self,
        value: &PropertyValueView<'a>,
    ) -> Result<Option<LayoutValue<'b>>, HybridError> {
        match value {
            PropertyValueView::F32(value) => Ok(Some(LayoutValue::Number(*value))),
            PropertyValueView::DimPair(a, b) => Ok(Some(LayoutValue::Pair(*a, *b))),
            PropertyValueView::StringRef(value) => Ok(Some(LayoutValue::Text(value))),
            PropertyValueView::Rgba(_) => Ok(None),
            PropertyValueView::TokenRef(index) => {
                let value = self.base.resolve_theme_token(*index)
                    .ok_or(HybridError::InvalidThemeToken(*index))?;
                self.base_layout_value(&value)
            }
            PropertyValueView::SignalRef(index) => {
                let signal = self.base.signals().get(*index as usize)
                    .ok_or(HybridError::InvalidSignalIndex(*index))?;
                if signal.kind != 2 { return Err(HybridError::InvalidSignalKind); }
                Ok(Some(LayoutValue::Number(self.base_signal_value(*index)?)))
            }
            PropertyValueView::Conditional { signal, value } => {
                let signal_ref = *signal;
                let signal = self.base.signals().get(signal_ref as usize)
                    .ok_or(HybridError::InvalidSignalIndex(signal_ref))?;
                if signal.kind != 1 { return Err(HybridError::InvalidSignalKind); }
                if self.base_signal_value(signal_ref)? == 0.0 { return Ok(None); }
                self.base_layout_value(value)
            }
        }
    }

    fn overlay_layout_value<'b>(
        &'b self,
        value: &'b PropertyValue,
    ) -> Result<Option<LayoutValue<'b>>, HybridError> {
        match value {
            PropertyValue::F32(value) => Ok(Some(LayoutValue::Number(*value))),
            PropertyValue::DimPair(a, b) => Ok(Some(LayoutValue::Pair(*a, *b))),
            PropertyValue::String(value) => Ok(Some(LayoutValue::Text(value.as_str()))),
            PropertyValue::Rgba(_) => Ok(None),
            PropertyValue::TokenRef(index) => {
                let value = self.base.resolve_theme_token(*index)
                    .ok_or(HybridError::InvalidThemeToken(*index))?;
                self.base_layout_value(&value)
            }
        }
    }

    fn layout_node<'b>(&'b self, reference: NodeRef) -> Result<(NodeKind, Vec<LayoutProperty<'b>>), HybridError> {
        match reference {
            NodeRef::Base(index) => {
                let node = self.base.node(index).ok_or(HybridError::BaseNodeOutOfRange(index))?;
                let mut props = Vec::new();
                for property in self.base.properties_for(node) {
                    let Some(value) = self.base_layout_value(&property.value)? else { continue; };
                    props.push(LayoutProperty { key: property.key, value });
                }
                Ok((node.kind, props))
            }
            NodeRef::Overlay(id) => {
                let node = &self.overlay(id)?.node;
                let mut props = Vec::new();
                for property in &node.props {
                    let value = match property.binding {
                        BindingMode::Signal(index) => {
                            let signal = self.overlay_signals.get(index as usize)
                                .ok_or(HybridError::InvalidSignalIndex(index))?;
                            match signal.kind {
                                crate::SignalKind::Bool => {
                                    if signal.current_value == 0.0 { continue; }
                                    self.overlay_layout_value(&property.value)?
                                }
                                crate::SignalKind::F32 => Some(LayoutValue::Number(signal.current_value)),
                                _ => return Err(HybridError::InvalidSignalKind),
                            }
                        }
                        BindingMode::Token => {
                            let PropertyValue::TokenRef(index) = &property.value else {
                                return Err(HybridError::InvalidThemeToken(u32::MAX));
                            };
                            let value = self.base.resolve_theme_token(*index)
                                .ok_or(HybridError::InvalidThemeToken(*index))?;
                            self.base_layout_value(&value)?
                        }
                        BindingMode::Literal => {
                            if matches!(&property.value, PropertyValue::TokenRef(_)) {
                                return Err(HybridError::InvalidThemeToken(u32::MAX));
                            }
                            self.overlay_layout_value(&property.value)?
                        }
                    };
                    let Some(value) = value else { continue; };
                    props.push(LayoutProperty { key: property.key, value });
                }
                Ok((node.kind, props))
            }
        }
    }

    fn owned_base_value(&self, value: &PropertyValueView<'_>) -> Result<PropertyValue, HybridError> {
        match value {
            PropertyValueView::F32(value) => Ok(PropertyValue::F32(*value)),
            PropertyValueView::Rgba(value) => Ok(PropertyValue::Rgba(*value)),
            PropertyValueView::DimPair(a, b) => Ok(PropertyValue::DimPair(*a, *b)),
            PropertyValueView::StringRef(value) => Ok(PropertyValue::String((*value).to_owned())),
            PropertyValueView::SignalRef(index) => {
                let signal = self.base.signals().get(*index as usize)
                    .ok_or(HybridError::InvalidSignalIndex(*index))?;
                match signal.kind {
                    2 => Ok(PropertyValue::F32(self.base_signal_value(*index)?)),
                    3 => Ok(PropertyValue::String(signal.string_value.unwrap_or_default().to_owned())),
                    _ => Err(HybridError::InvalidSignalKind),
                }
            }
            PropertyValueView::Conditional { value, .. } => self.owned_base_value(value),
            PropertyValueView::TokenRef(index) => {
                let resolved = self.base.resolve_theme_token(*index)
                    .ok_or(HybridError::InvalidThemeToken(*index))?;
                self.owned_base_value(&resolved)
            }
        }
    }

    fn flattened_node(&self, reference: NodeRef) -> Result<(SceneNode, Vec<NodeRef>), HybridError> {
        match reference {
            NodeRef::Base(index) => {
                let raw = self.base.node(index).ok_or(HybridError::BaseNodeOutOfRange(index))?;
                let mut node = SceneNode::new(raw.kind);
                node.id = self.base.node_id(raw).map(str::to_owned);
                node.payload = raw.payload.map(str::to_owned);
                for property in self.base.properties_for(raw) {
                    if property.key == PropertyKey::NodeId { continue; }
                    let (value, binding) = match &property.value {
                        PropertyValueView::SignalRef(signal) => (
                            self.owned_base_value(&property.value)?,
                            BindingMode::Signal(*signal),
                        ),
                        PropertyValueView::Conditional { signal, value } => (
                            self.owned_base_value(value)?,
                            BindingMode::Signal(*signal),
                        ),
                        PropertyValueView::TokenRef(_) => (
                            self.owned_base_value(&property.value)?,
                            BindingMode::Literal,
                        ),
                        _ => (self.owned_base_value(&property.value)?, BindingMode::Literal),
                    };
                    node.props.push(crate::Property { key: property.key, value, binding });
                }
                let children = self.children_of(reference)?;
                Ok((node, children))
            }
            NodeRef::Overlay(id) => {
                let overlay = self.overlay(id)?;
                let mut node = overlay.node.clone();
                node.children.clear();
                let base_signal_count = self.base.signals().len() as u32;
                for property in &mut node.props {
                    if let BindingMode::Signal(index) = property.binding {
                        property.binding = BindingMode::Signal(
                            base_signal_count.checked_add(index)
                                .ok_or(HybridError::InvalidSignalIndex(index))?,
                        );
                    }
                    if let PropertyValue::TokenRef(index) = &property.value {
                        let index = *index;
                        let value = self.base.resolve_theme_token(index)
                            .ok_or(HybridError::InvalidThemeToken(index))?;
                        property.value = self.owned_base_value(&value)?;
                        property.binding = BindingMode::Literal;
                    }
                }
                Ok((node, self.children_of(reference)?))
            }
        }
    }

    /// Materialize the effective scene (base + Replace/Hide/InsertChildren
    /// patches + generational overlays) as one canonical tree. The base SGBIN
    /// remains immutable; this allocation is intended for snapshot/export,
    /// not for per-frame layout.
    pub fn flatten_resolved_document(&self) -> Result<crate::ResolvedDocument, HybridError> {
        struct FlatNode {
            node: SceneNode,
            children: Vec<usize>,
        }
        let mut flat: Vec<FlatNode> = Vec::new();
        let mut seen: HashSet<NodeRef> = HashSet::new();
        let mut pending = vec![(NodeRef::Base(0), None::<usize>)];
        while let Some((raw_reference, parent)) = pending.pop() {
            let Some(reference) = self.effective_ref(raw_reference)? else { continue; };
            if !seen.insert(reference) {
                return Err(HybridError::CycleOrRepeatedParent(reference));
            }
            let (node, children) = self.flattened_node(reference)?;
            let index = flat.len();
            flat.push(FlatNode { node, children: Vec::new() });
            if let Some(parent_index) = parent {
                flat.get_mut(parent_index).ok_or(HybridError::InvalidTree)?
                    .children.push(index);
            }
            for child in children.into_iter().rev() {
                pending.push((child, Some(index)));
            }
        }
        if flat.is_empty() { return Err(HybridError::RootCannotBeHidden); }

        let mut built: Vec<Option<SceneNode>> =
            flat.iter().map(|_| None).collect();
        for index in (0..flat.len()).rev() {
            let mut node = flat[index].node.clone();
            for child_index in &flat[index].children {
                let child = built.get_mut(*child_index)
                    .and_then(Option::take).ok_or(HybridError::InvalidTree)?;
                node.children.push(child);
            }
            built[index] = Some(node);
        }

        let mut signals = Vec::with_capacity(
            self.base.signals().len() + self.overlay_signals.len(),
        );
        for signal in self.base.signals() {
            let kind = match signal.kind {
                1 => crate::SignalKind::Bool,
                2 => crate::SignalKind::F32,
                3 => crate::SignalKind::String,
                _ => return Err(HybridError::InvalidSignalKind),
            };
            let easing = match signal.easing {
                0 => crate::EasingFunction::Linear,
                1 => crate::EasingFunction::Spring,
                2 => crate::EasingFunction::Tween,
                _ => return Err(HybridError::InvalidSignalKind),
            };
            signals.push(Signal {
                kind, easing, source_signal: signal.source_signal,
                params: signal.params,
                current_value: match kind {
                    crate::SignalKind::Bool | crate::SignalKind::F32 =>
                        self.base_signal_value(signals.len() as u32)?,
                    crate::SignalKind::String => 0.0,
                },
                string_value: signal.string_value.map(str::to_owned),
            });
        }
        signals.extend(self.overlay_signals.iter().cloned());
        Ok(crate::ResolvedDocument {
            root: built[0].take().ok_or(HybridError::InvalidTree)?,
            // Token references are resolved to their concrete values while
            // flattening, so the resulting snapshot is self-contained.
            theme: Vec::new(),
            signals,
        })
    }

    fn combined_layout_nodes(&self) -> Result<Vec<LayoutNode<'_>>, HybridError> {
        let mut nodes: Vec<LayoutNode<'_>> = Vec::new();
        let mut seen: HashSet<NodeRef> = HashSet::new();
        let mut pending = vec![(NodeRef::Base(0), None::<usize>)];
        while let Some((raw_reference, parent)) = pending.pop() {
            let Some(reference) = self.effective_ref(raw_reference)? else { continue; };
            if !seen.insert(reference) {
                return Err(HybridError::CycleOrRepeatedParent(reference));
            }
            let (kind, props) = self.layout_node(reference)?;
            let index = nodes.len();
            nodes.push(LayoutNode { kind, props, children: Vec::new() });
            if let Some(parent_index) = parent { nodes[parent_index].children.push(index); }

            let children = self.children_of(reference)?;
            for child in children.into_iter().rev() {
                pending.push((child, Some(index)));
            }
        }
        if nodes.is_empty() { return Err(HybridError::RootCannotBeHidden); }
        Ok(nodes)
    }
}

/// Compute layout on the effective base + overlay tree in O(N), without
/// rewriting or copying the SGBIN data section.
pub fn compute_layout_hybrid(
    scene: &HybridScene<'_>,
    constraints: Constraints,
) -> Result<LayoutResult, HybridError> {
    let nodes = scene.combined_layout_nodes()?;
    compute_layout_nodes(&nodes, constraints).map_err(HybridError::Layout)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sgbin_writer::write_sgbin;
    use crate::{Property, PropertyKey, PropertyValue, ResolvedDocument};

    fn base_tree() -> Vec<u8> {
        let mut root = SceneNode::new(NodeKind::Col);
        root.children.push(SceneNode::new(NodeKind::Box));
        root.children.push(SceneNode::new(NodeKind::Box));
        write_sgbin(&ResolvedDocument::new(root)).expect("write")
    }

    #[test]
    fn compositor_only_overlay_updates_do_not_request_layout() {
        let bytes = base_tree();
        let view = SceneGraphView::parse_zero_copy(&bytes).expect("parse");
        let mut scene = HybridScene::new(view);
        let id = scene.insert_overlay(SceneNode::new(NodeKind::Box), vec![]).expect("insert");
        let mut replacement = SceneNode::new(NodeKind::Box);
        replacement.set_property(Property::literal(PropertyKey::Opacity, PropertyValue::F32(0.5)));
        assert_eq!(
            scene.update_overlay_with_invalidation(id, replacement).expect("update"),
            SceneInvalidation::CompositorOnly
        );
    }

    #[test]
    fn background_and_color_overlay_updates_are_compositor_only() {
        let bytes = base_tree();
        let view = SceneGraphView::parse_zero_copy(&bytes).expect("parse");
        let mut scene = HybridScene::new(view);
        let id = scene.insert_overlay(SceneNode::new(NodeKind::Box), vec![]).expect("insert");
        let mut replacement = SceneNode::new(NodeKind::Box);
        replacement.set_property(Property::literal(PropertyKey::Background,
            PropertyValue::Rgba(0xff336699)));
        replacement.set_property(Property::literal(PropertyKey::Color,
            PropertyValue::Rgba(0xffffffff)));
        assert_eq!(
            scene.update_overlay_with_invalidation(id, replacement).expect("update"),
            SceneInvalidation::CompositorOnly
        );
    }

    #[test]
    fn layout_affecting_overlay_updates_request_layout() {
        let bytes = base_tree();
        let view = SceneGraphView::parse_zero_copy(&bytes).expect("parse");
        let mut scene = HybridScene::new(view);
        let id = scene.insert_overlay(SceneNode::new(NodeKind::Box), vec![]).expect("insert");
        let mut replacement = SceneNode::new(NodeKind::Box);
        replacement.set_property(Property::literal(PropertyKey::Width, PropertyValue::F32(80.0)));
        assert_eq!(
            scene.update_overlay_with_invalidation(id, replacement).expect("update"),
            SceneInvalidation::Layout
        );
    }

    #[test]
    fn flatten_resolves_replace_hide_and_child_order_into_one_ast() {
        let mut root = SceneNode::new(NodeKind::Row);
        root.id = Some("root".into());
        root.children.push(SceneNode::new(NodeKind::Text).with_payload("old"));
        root.children.push(SceneNode::new(NodeKind::Box));
        let base = write_sgbin(&ResolvedDocument::new(root)).expect("write");
        let view = SceneGraphView::parse_zero_copy(&base).expect("parse");
        let before = view.bytes().to_vec();
        let mut scene = HybridScene::new(view);

        let replacement = SceneNode::new(NodeKind::Text).with_payload("replacement");
        let inserted = SceneNode::new(NodeKind::Text).with_payload("inserted");
        let replace_id = scene.insert_overlay(replacement, vec![]).expect("replacement");
        let inserted_id = scene.insert_overlay(inserted, vec![]).expect("inserted");
        scene.set_patch(1, PatchAction::Replace(replace_id)).expect("replace");
        scene.set_patch(0, PatchAction::InsertChildren(vec![
            NodeRef::Overlay(inserted_id),
            NodeRef::Base(1),
        ])).expect("ordered children");

        let flattened = scene.flatten_resolved_document().expect("flatten");
        assert_eq!(flattened.root.children.len(), 2);
        assert_eq!(flattened.root.children[0].payload.as_deref(), Some("inserted"));
        assert_eq!(flattened.root.children[1].payload.as_deref(), Some("replacement"));
        assert_eq!(scene.base().bytes(), before.as_slice());

        let bytes = write_sgbin(&flattened).expect("snapshot write");
        let parsed = SceneGraphView::parse_zero_copy(&bytes).expect("snapshot parse");
        assert_eq!(parsed.nodes().len(), 3);
    }

    #[test]
    fn generation_changes_when_a_slot_is_reused() {
        let bytes = base_tree();
        let view = SceneGraphView::parse_zero_copy(&bytes).expect("parse");
        let mut scene = HybridScene::new(view);
        let first = scene.insert_overlay(SceneNode::new(NodeKind::Text), vec![]).expect("insert");
        scene.remove_overlay(first).expect("remove");
        let second = scene.insert_overlay(SceneNode::new(NodeKind::Text), vec![]).expect("insert again");
        assert_eq!(first.slot, second.slot);
        assert_ne!(first.generation, second.generation);
        assert!(matches!(scene.overlay(first), Err(HybridError::StaleOverlayId(_))));
    }

    #[test]
    fn base_boolean_signal_classifies_compositor_only_style() {
        let mut root = SceneNode::new(NodeKind::Box);
        root.props.push(Property::literal(PropertyKey::Opacity, PropertyValue::F32(1.0)));
        root.props.push(Property {
            key: PropertyKey::Opacity,
            value: PropertyValue::F32(0.5),
            binding: BindingMode::Signal(0),
        });
        let mut document = ResolvedDocument::new(root);
        document.signals.push(Signal {
            kind: crate::SignalKind::Bool, easing: crate::EasingFunction::Linear,
            source_signal: 0, params: [0.0; 3], current_value: 0.0, string_value: None,
        });
        let bytes = write_sgbin(&document).expect("write");
        let view = SceneGraphView::parse_zero_copy(&bytes).expect("parse");
        let mut scene = HybridScene::new(view);
        assert_eq!(
            scene.set_signal_value_with_invalidation(0, 1.0).expect("signal update"),
            SceneInvalidation::CompositorOnly
        );
    }

    #[test]
    fn base_signal_that_changes_width_requires_layout() {
        let mut root = SceneNode::new(NodeKind::Box);
        root.props.push(Property::literal(PropertyKey::Width, PropertyValue::F32(40.0)));
        root.props.push(Property {
            key: PropertyKey::Width,
            value: PropertyValue::F32(80.0),
            binding: BindingMode::Signal(0),
        });
        let mut document = ResolvedDocument::new(root);
        document.signals.push(Signal {
            kind: crate::SignalKind::Bool, easing: crate::EasingFunction::Linear,
            source_signal: 0, params: [0.0; 3], current_value: 0.0, string_value: None,
        });
        let bytes = write_sgbin(&document).expect("write");
        let view = SceneGraphView::parse_zero_copy(&bytes).expect("parse");
        let mut scene = HybridScene::new(view);
        assert_eq!(
            scene.set_signal_value_with_invalidation(0, 1.0).expect("signal update"),
            SceneInvalidation::Layout
        );
    }

    #[test]
    fn hide_patch_removes_a_base_child_from_effective_layout() {
        let bytes = base_tree();
        let view = SceneGraphView::parse_zero_copy(&bytes).expect("parse");
        let mut scene = HybridScene::new(view);
        scene.set_patch(1, PatchAction::Hide).expect("hide");
        let result = compute_layout_hybrid(&scene, Constraints::default()).expect("layout");
        assert_eq!(result.boxes.len(), 2);
    }

    #[test]
    fn stale_overlay_reference_is_reported() {
        let bytes = base_tree();
        let view = SceneGraphView::parse_zero_copy(&bytes).expect("parse");
        let mut scene = HybridScene::new(view);
        let id = scene.insert_overlay(SceneNode::new(NodeKind::Text), vec![]).expect("insert");
        scene.set_patch(1, PatchAction::Replace(id)).expect("replace");
        scene.remove_overlay(id).expect("remove");
        assert!(matches!(compute_layout_hybrid(&scene, Constraints::default()),
            Err(HybridError::StaleOverlayId(_))));
    }

    #[test]
    fn ordered_children_patch_reorders_base_children_without_touching_base() {
        let mut root = SceneNode::new(NodeKind::Row);
        let mut narrow = SceneNode::new(NodeKind::Box);
        narrow.set_property(Property::literal(PropertyKey::Width, PropertyValue::F32(10.0)));
        narrow.set_property(Property::literal(PropertyKey::Height, PropertyValue::F32(4.0)));
        let mut wide = SceneNode::new(NodeKind::Box);
        wide.set_property(Property::literal(PropertyKey::Width, PropertyValue::F32(20.0)));
        wide.set_property(Property::literal(PropertyKey::Height, PropertyValue::F32(4.0)));
        root.children.extend([narrow, wide]);
        let bytes = write_sgbin(&ResolvedDocument::new(root)).expect("write");
        let before = bytes.clone();
        let view = SceneGraphView::parse_zero_copy(&bytes).expect("parse");
        let mut scene = HybridScene::new(view);
        scene.set_patch(0, PatchAction::InsertChildren(vec![
            NodeRef::Base(2), NodeRef::Base(1),
        ])).expect("reorder");
        let result = compute_layout_hybrid(&scene, Constraints::default()).expect("layout");
        assert_eq!(result.boxes[1].width, 20.0);
        assert_eq!(result.boxes[2].width, 10.0);
        assert_eq!(scene.base().bytes(), before.as_slice());
    }

    #[test]
    fn overlay_children_cannot_hide_nested_ast_nodes() {
        let bytes = base_tree();
        let view = SceneGraphView::parse_zero_copy(&bytes).expect("parse");
        let mut scene = HybridScene::new(view);
        let mut node = SceneNode::new(NodeKind::Col);
        node.children.push(SceneNode::new(NodeKind::Box));
        assert!(matches!(scene.insert_overlay(node, vec![]), Err(HybridError::NestedOverlayChildren)));
    }

    #[test]
    fn a_reparented_ancestor_is_rejected_as_a_cycle() {
        let bytes = base_tree();
        let view = SceneGraphView::parse_zero_copy(&bytes).expect("parse");
        let mut scene = HybridScene::new(view);
        scene.set_patch(1, PatchAction::InsertChildren(vec![NodeRef::Base(0)])).expect("patch");
        assert!(matches!(compute_layout_hybrid(&scene, Constraints::default()),
            Err(HybridError::CycleOrRepeatedParent(_))));
    }

    #[test]
    fn base_boolean_state_override_changes_layout_without_rewriting_sgbin() {
        let mut root = SceneNode::new(NodeKind::Box);
        root.props.push(Property::literal(PropertyKey::Width, PropertyValue::F32(10.0)));
        root.props.push(Property {
            key: PropertyKey::Width,
            value: PropertyValue::F32(20.0),
            binding: BindingMode::Signal(0),
        });
        let mut document = ResolvedDocument::new(root);
        document.signals.push(Signal {
            kind: crate::SignalKind::Bool,
            easing: crate::EasingFunction::Linear,
            source_signal: 0,
            params: [0.0; 3],
            current_value: 0.0,
            string_value: None,
        });
        let bytes = write_sgbin(&document).expect("write");
        let before = bytes.clone();
        let view = SceneGraphView::parse_zero_copy(&bytes).expect("parse");
        let mut scene = HybridScene::new(view);

        let inactive = compute_layout_hybrid(&scene, Constraints::default()).expect("inactive layout");
        assert_eq!(inactive.boxes[0].width, 10.0);

        scene.set_signal_value(0, 1.0).expect("activate state");
        let active = compute_layout_hybrid(&scene, Constraints::default()).expect("active layout");
        assert_eq!(active.boxes[0].width, 20.0);

        scene.set_signal_value(0, 0.0).expect("deactivate state");
        let inactive_again = compute_layout_hybrid(&scene, Constraints::default()).expect("inactive layout");
        assert_eq!(inactive_again.boxes[0].width, 10.0);
        assert_eq!(scene.base().bytes(), before.as_slice());
    }

    #[test]
    fn patch_mutations_do_not_change_base_bytes() {
        let bytes = base_tree();
        let before = bytes.clone();
        let view = SceneGraphView::parse_zero_copy(&bytes).expect("parse");
        let mut scene = HybridScene::new(view);
        let mut replacement = SceneNode::new(NodeKind::Text).with_payload("changed");
        replacement.set_property(Property::literal(PropertyKey::Grow, PropertyValue::F32(1.0)));
        let id = scene.insert_overlay(replacement, vec![]).expect("insert");
        scene.set_patch(1, PatchAction::Replace(id)).expect("replace");
        assert_eq!(scene.base().bytes(), before.as_slice());
    }
}