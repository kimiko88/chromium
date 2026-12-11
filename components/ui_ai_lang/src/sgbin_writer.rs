// Copyright 2026
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#![forbid(unsafe_code)]

//! Canonical SGBIN v1 writer. All offsets are checked and every record is
//! emitted little-endian; no host-layout casts or unsafe code are used.

use std::collections::HashMap;

use crate::{
    BindingMode, Property, PropertyKey, PropertyValue, ResolvedDocument, SceneNode, Signal,
    ThemeToken, DocumentError,
};

const HEADER_BYTES: usize = 32;
const NODE_BYTES: usize = 32;
const PROP_BYTES: usize = 16;
const SIGNAL_BYTES: usize = 32;
const NONE_INDEX: u32 = u32::MAX;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SgbinWriteError {
    InvalidDocument(DocumentError),
    TooLarge,
    TooManyProperties,
    TooManyStrings,
    InvalidThemeToken(u32),
    UnsupportedStringSignal,
    UnsupportedConditionalValue(PropertyKey),
}

impl From<DocumentError> for SgbinWriteError {
    fn from(value: DocumentError) -> Self { Self::InvalidDocument(value) }
}

#[derive(Default)]
struct StringInterner {
    values: Vec<String>,
    indices: HashMap<String, u32>,
}
impl StringInterner {
    fn intern(&mut self, value: &str) -> Result<u32, SgbinWriteError> {
        if let Some(index) = self.indices.get(value) { return Ok(*index); }
        let index = u32::try_from(self.values.len()).map_err(|_| SgbinWriteError::TooManyStrings)?;
        let owned = value.to_owned();
        self.values.push(owned.clone());
        self.indices.insert(owned, index);
        Ok(index)
    }
}

#[derive(Clone)]
struct EncodedProperty {
    key: u16,
    tag: u16,
    binding: u32,
    payload: [u8; 8],
}

struct FlatNode {
    kind: u16,
    prop_start: u32,
    prop_count: u16,
    child_indices: Vec<usize>,
    payload_string: u32,
    signal_binding: u32,
    subtree_nodes: u32,
}

fn push_u16(dst: &mut Vec<u8>, value: u16) { dst.extend_from_slice(&value.to_le_bytes()); }
fn push_u32(dst: &mut Vec<u8>, value: u32) { dst.extend_from_slice(&value.to_le_bytes()); }
fn push_u64(dst: &mut Vec<u8>, value: u64) { dst.extend_from_slice(&value.to_le_bytes()); }
fn push_f32(dst: &mut Vec<u8>, value: f32) { push_u32(dst, value.to_bits()); }

fn align8(bytes: &mut Vec<u8>) {
    while bytes.len() % 8 != 0 { bytes.push(0); }
}

fn encode_property(
    property: &Property,
    strings: &mut StringInterner,
    theme_string_indices: &[u32],
) -> Result<EncodedProperty, SgbinWriteError> {
    let (tag, payload) = match &property.value {
        PropertyValue::F32(value) => {
            let mut payload = [0; 8];
            payload[..4].copy_from_slice(&value.to_bits().to_le_bytes());
            (1, payload)
        }
        PropertyValue::Rgba(value) => {
            let mut payload = [0; 8];
            payload[..4].copy_from_slice(&value.to_le_bytes());
            (4, payload)
        }
        PropertyValue::DimPair(a, b) => {
            let mut payload = [0; 8];
            payload[..4].copy_from_slice(&a.to_bits().to_le_bytes());
            payload[4..].copy_from_slice(&b.to_bits().to_le_bytes());
            (5, payload)
        }
        PropertyValue::TokenRef(index) => {
            let string_index = *theme_string_indices.get(*index as usize)
                .ok_or(SgbinWriteError::InvalidThemeToken(*index))?;
            let mut payload = [0; 8];
            payload[..4].copy_from_slice(&string_index.to_le_bytes());
            (7, payload)
        }
        PropertyValue::String(value) => {
            let index = strings.intern(value)?;
            let mut payload = [0; 8];
            payload[..4].copy_from_slice(&index.to_le_bytes());
            (8, payload)
        }
    };
    let binding = match property.binding {
        BindingMode::Literal => 0,
        BindingMode::Signal(_) => 1,
        BindingMode::Token => 2,
    };
    Ok(EncodedProperty {
        key: property.key as u16,
        tag,
        binding,
        payload,
    })
}

fn encode_signal(signal: &Signal, out: &mut Vec<u8>) {
    let kind = match signal.kind {
        crate::SignalKind::Bool => 1,
        crate::SignalKind::F32 => 2,
        crate::SignalKind::String => 3,
    };
    let easing = match signal.easing {
        crate::EasingFunction::Linear => 0,
        crate::EasingFunction::Spring => 1,
        crate::EasingFunction::Tween => 2,
    };
    out.push(kind);
    out.push(easing);
    push_u16(out, 0);
    push_u32(out, signal.source_signal);
    for value in signal.params { push_f32(out, value); }
    // String values live in the StringPool extension; current_val is reserved
    // and canonicalized to zero for kind=String.
    push_f32(out, if signal.kind == crate::SignalKind::String { 0.0 } else { signal.current_value });
    push_u64(out, 0);
}

fn encode_node(node: &FlatNode, out: &mut Vec<u8>) -> Result<(), SgbinWriteError> {
    let child_count = u32::try_from(node.child_indices.len()).map_err(|_| SgbinWriteError::TooLarge)?;
    let subtree_bytes = node.subtree_nodes.checked_mul(NODE_BYTES as u32)
        .ok_or(SgbinWriteError::TooLarge)?;
    push_u16(out, node.kind);
    push_u16(out, 0);
    push_u32(out, node.prop_start);
    push_u16(out, node.prop_count);
    push_u16(out, 0);
    push_u32(out, child_count);
    push_u32(out, subtree_bytes);
    push_u32(out, node.payload_string);
    push_u32(out, node.signal_binding);
    push_u32(out, 0);
    Ok(())
}


fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        output.push(HEX[(byte >> 4) as usize] as char);
        output.push(HEX[(byte & 0x0f) as usize] as char);
    }
    output
}

fn theme_manifest_entry(
    token: &ThemeToken,
    strings: &mut StringInterner,
) -> Result<u32, SgbinWriteError> {
    let (tag, payload) = match &token.value {
        PropertyValue::F32(value) => {
            let mut payload = [0u8; 8];
            payload[..4].copy_from_slice(&value.to_bits().to_le_bytes());
            (1u16, payload)
        }
        PropertyValue::Rgba(value) => {
            let mut payload = [0u8; 8];
            payload[..4].copy_from_slice(&value.to_le_bytes());
            (4, payload)
        }
        PropertyValue::DimPair(a, b) => {
            let mut payload = [0u8; 8];
            payload[..4].copy_from_slice(&a.to_bits().to_le_bytes());
            payload[4..].copy_from_slice(&b.to_bits().to_le_bytes());
            (5, payload)
        }
        PropertyValue::TokenRef(index) => {
            let mut payload = [0u8; 8];
            payload[..4].copy_from_slice(&index.to_le_bytes());
            (7, payload)
        }
        PropertyValue::String(value) => {
            let index = strings.intern(value)?;
            let mut payload = [0u8; 8];
            payload[..4].copy_from_slice(&index.to_le_bytes());
            (8, payload)
        }
    };
    let namespace = match token.namespace {
        crate::ThemeNamespace::Color => 1,
        crate::ThemeNamespace::Radius => 2,
        crate::ThemeNamespace::Space => 3,
        crate::ThemeNamespace::Size => 4,
        crate::ThemeNamespace::Shadow => 5,
        crate::ThemeNamespace::Number => 6,
    };
    let descriptor = format!(
        "\u{1f}UIAI_THEME_V1|{namespace}|{}|{tag}|{}",
        hex_encode(token.name.as_bytes()),
        hex_encode(&payload),
    );
    strings.intern(&descriptor)
}

fn signal_string_manifest_entry(
    signal_index: u32,
    value: &str,
    strings: &mut StringInterner,
) -> Result<u32, SgbinWriteError> {
    let value_index = strings.intern(value)?;
    let descriptor = format!("\u{1f}UIAI_SIGNAL_STRING_V1|{signal_index}|{value_index}");
    strings.intern(&descriptor)
}

/// Compile a validated ResolvedDocument into the canonical SGBIN v1 format.
pub fn write_sgbin(document: &ResolvedDocument) -> Result<Vec<u8>, SgbinWriteError> {
    document.validate()?;

    let mut strings = StringInterner::default();
    // SGBIN v1 has no standalone ThemeTable. Theme descriptors are reserved
    // StringPool entries; TokenRef payloads point at these descriptor strings.
    let mut theme_string_indices = Vec::with_capacity(document.theme.len());
    for token in &document.theme {
        theme_string_indices.push(theme_manifest_entry(token, &mut strings)?);
    }
    // String values are stored as indexed StringPool extensions. The 32-byte
    // SignalTable record remains unchanged and carries kind=String, current=0.
    for (index, signal) in document.signals.iter().enumerate() {
        if signal.kind == crate::SignalKind::String {
            let value = signal.string_value.as_deref()
                .ok_or(SgbinWriteError::UnsupportedStringSignal)?;
            signal_string_manifest_entry(
                u32::try_from(index).map_err(|_| SgbinWriteError::TooLarge)?,
                value,
                &mut strings,
            )?;
        }
    }
    let mut properties: Vec<EncodedProperty> = Vec::new();
    let mut nodes: Vec<FlatNode> = Vec::new();

    // Explicit stack keeps deeply nested documents from consuming the call stack.
    let mut pending: Vec<(&SceneNode, Option<usize>)> = vec![(&document.root, None)];
    while let Some((node, parent)) = pending.pop() {
        let index = nodes.len();
        let prop_start = u32::try_from(properties.len()).map_err(|_| SgbinWriteError::TooManyProperties)?;
        let serialized_prop_count = node.props.len() + usize::from(node.id.is_some());
        let prop_count = u16::try_from(serialized_prop_count).map_err(|_| SgbinWriteError::TooManyProperties)?;
        let mut signal_binding = NONE_INDEX;

        for property in &node.props {
            let mut encoded = encode_property(property, &mut strings, &theme_string_indices)?;
            if let BindingMode::Signal(signal_index) = property.binding {
                let signal = document.signals.get(signal_index as usize)
                    .ok_or(SgbinWriteError::InvalidDocument(DocumentError::InvalidSignalIndex(signal_index)))?;
                if signal_binding == NONE_INDEX { signal_binding = signal_index; }
                let encoded_value: [u8; 4] = encoded.payload[..4].try_into()
                    .map_err(|_| SgbinWriteError::UnsupportedConditionalValue(property.key))?;
                encoded.payload = [0; 8];
                encoded.payload[..4].copy_from_slice(&signal_index.to_le_bytes());
                match signal.kind {
                    crate::SignalKind::Bool => {
                        if encoded.tag == 5 {
                            return Err(SgbinWriteError::UnsupportedConditionalValue(property.key));
                        }
                        // Boolean signals gate a static property value. Store
                        // the signal index and value payload in the same 8-byte
                        // record without losing CSS values such as opacity:0.5.
                        encoded.payload[4..8].copy_from_slice(&encoded_value);
                    }
                    crate::SignalKind::F32 => {
                        if encoded.tag != 1 {
                            return Err(SgbinWriteError::UnsupportedConditionalValue(property.key));
                        }
                        // Numeric signals supply the property's live value.
                    }
                    crate::SignalKind::String => return Err(SgbinWriteError::UnsupportedStringSignal),
                }
            }
            properties.push(encoded);
        }
        if let Some(id) = &node.id {
            let id_property = Property::literal(PropertyKey::NodeId, PropertyValue::String(id.clone()));
            properties.push(encode_property(&id_property, &mut strings, &theme_string_indices)?);
        }

        let payload_string = match &node.payload {
            Some(payload) => strings.intern(payload)?,
            None => NONE_INDEX,
        };
        nodes.push(FlatNode {
            kind: node.kind as u16,
            prop_start,
            prop_count,
            child_indices: Vec::with_capacity(node.children.len()),
            payload_string,
            signal_binding,
            subtree_nodes: 1,
        });
        if let Some(parent_index) = parent { nodes[parent_index].child_indices.push(index); }

        for child in node.children.iter().rev() {
            pending.push((child, Some(index)));
        }
    }

    // Subtree sizes are computed bottom-up over the preorder index.
    for index in (0..nodes.len()).rev() {
        let children = nodes[index].child_indices.clone();
        let mut count = 1u32;
        for child in children {
            count = count.checked_add(nodes[child].subtree_nodes).ok_or(SgbinWriteError::TooLarge)?;
        }
        nodes[index].subtree_nodes = count;
    }

    if nodes.len() > (u32::MAX as usize / NODE_BYTES) {
        return Err(SgbinWriteError::TooLarge);
    }

    let mut out = vec![0u8; HEADER_BYTES];

    // StringPool: count, reserved, index table, UTF-8 data.
    let string_offset = u32::try_from(out.len()).map_err(|_| SgbinWriteError::TooLarge)?;
    push_u32(&mut out, u32::try_from(strings.values.len()).map_err(|_| SgbinWriteError::TooManyStrings)?);
    push_u32(&mut out, 0);
    let entries_start = out.len();
    let data_start = entries_start.checked_add(strings.values.len().checked_mul(8).ok_or(SgbinWriteError::TooLarge)?)
        .ok_or(SgbinWriteError::TooLarge)?;
    let mut data = Vec::new();
    let mut entries = Vec::with_capacity(strings.values.len());
    for value in &strings.values {
        let relative = data_start.checked_sub(string_offset as usize)
            .and_then(|base| base.checked_add(data.len()))
            .ok_or(SgbinWriteError::TooLarge)?;
        let rel_off = u32::try_from(relative).map_err(|_| SgbinWriteError::TooLarge)?;
        let len = u32::try_from(value.len()).map_err(|_| SgbinWriteError::TooLarge)?;
        entries.push((rel_off, len));
        data.extend_from_slice(value.as_bytes());
    }
    for (rel_off, len) in entries { push_u32(&mut out, rel_off); push_u32(&mut out, len); }
    out.extend_from_slice(&data);
    align8(&mut out);

    let signal_offset = u32::try_from(out.len()).map_err(|_| SgbinWriteError::TooLarge)?;
    for signal in &document.signals { encode_signal(signal, &mut out); }
    align8(&mut out);

    let prop_offset = u32::try_from(out.len()).map_err(|_| SgbinWriteError::TooLarge)?;
    for property in &properties {
        push_u16(&mut out, property.key);
        push_u16(&mut out, property.tag);
        push_u32(&mut out, property.binding);
        out.extend_from_slice(&property.payload);
    }
    align8(&mut out);

    let root_offset = u32::try_from(out.len()).map_err(|_| SgbinWriteError::TooLarge)?;
    for node in &nodes { encode_node(node, &mut out)?; }
    let total_len = u32::try_from(out.len()).map_err(|_| SgbinWriteError::TooLarge)?;

    out[0..4].copy_from_slice(b"SGB1");
    out[4..6].copy_from_slice(&1u16.to_le_bytes());
    out[6..8].copy_from_slice(&0u16.to_le_bytes());
    out[8..12].copy_from_slice(&0u32.to_le_bytes());
    out[12..16].copy_from_slice(&root_offset.to_le_bytes());
    out[16..20].copy_from_slice(&string_offset.to_le_bytes());
    out[20..24].copy_from_slice(&signal_offset.to_le_bytes());
    out[24..28].copy_from_slice(&prop_offset.to_le_bytes());
    out[28..32].copy_from_slice(&total_len.to_le_bytes());

    // Keep record-size constants tied to the actual emitted layout.
    debug_assert_eq!(NODE_BYTES, 32);
    debug_assert_eq!(PROP_BYTES, 16);
    debug_assert_eq!(SIGNAL_BYTES, 32);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{NodeKind, PropertyKey, PropertyValue, SceneNode};

    #[test]
    fn writer_emits_header_and_roundtrippable_scene() {
        let mut root = SceneNode::new(NodeKind::Col);
        root.id = Some("root".into());
        root.set_property(Property::literal(PropertyKey::Gap, PropertyValue::F32(8.0)));
        root.set_property(Property {
            key: PropertyKey::Opacity,
            value: PropertyValue::F32(1.0),
            binding: BindingMode::Signal(0),
        });
        root.children.push(SceneNode::new(NodeKind::Text).with_payload("alpha"));
        let mut document = ResolvedDocument::new(root);
        document.signals.push(crate::Signal {
            kind: crate::SignalKind::F32,
            easing: crate::EasingFunction::Linear,
            source_signal: 0,
            params: [0.0; 3],
            current_value: 0.75,
            string_value: None,
        });
        let bytes = write_sgbin(&document).expect("write");
        assert_eq!(&bytes[..4], b"SGB1");
        assert_eq!(u16::from_le_bytes([bytes[4], bytes[5]]), 1);
        assert_eq!(u32::from_le_bytes(bytes[28..32].try_into().unwrap()) as usize, bytes.len());
        let view = crate::sgbin::SceneGraphView::parse_zero_copy(&bytes).expect("parse");
        assert_eq!(view.nodes().len(), 2);
        assert_eq!(view.root().expect("root").children, vec![1]);
        assert_eq!(view.root().expect("root").payload, None);
        let root_properties = view.properties_for(view.root().expect("root"));
        assert!(root_properties.iter().any(|property|
            property.key == PropertyKey::NodeId &&
            property.value == crate::sgbin::PropertyValueView::StringRef("root")));
        assert!(root_properties.iter().any(|property|
            property.key == PropertyKey::Opacity &&
            property.value == crate::sgbin::PropertyValueView::SignalRef(0)));
        assert_eq!(view.signals()[0].current_value, 0.75);
    }

    #[test]
    fn string_signal_values_roundtrip_through_a_versioned_stringpool_descriptor() {
        let document = ResolvedDocument {
            root: SceneNode::new(NodeKind::Col),
            theme: Vec::new(),
            signals: vec![crate::Signal {
                kind: crate::SignalKind::String,
                easing: crate::EasingFunction::Linear,
                source_signal: 0,
                params: [0.0; 3],
                current_value: 0.0,
                string_value: Some("hello · UI-AI".into()),
            }],
        };
        let bytes = write_sgbin(&document).expect("write string signal");
        let view = crate::sgbin::SceneGraphView::parse_zero_copy(&bytes).expect("parse string signal");
        assert_eq!(view.signals()[0].kind, 3);
        assert_eq!(view.signals()[0].string_value, Some("hello · UI-AI"));
    }

    #[test]
    fn boolean_signal_preserves_the_conditional_property_value() {
        let mut root = SceneNode::new(NodeKind::Box);
        root.set_property(Property {
            key: PropertyKey::Opacity,
            value: PropertyValue::F32(0.5),
            binding: BindingMode::Signal(0),
        });
        let mut document = ResolvedDocument::new(root);
        document.signals.push(crate::Signal {
            kind: crate::SignalKind::Bool,
            easing: crate::EasingFunction::Linear,
            source_signal: 0,
            params: [0.0; 3],
            current_value: 1.0,
            string_value: None,
        });
        let bytes = write_sgbin(&document).expect("write");
        let view = crate::sgbin::SceneGraphView::parse_zero_copy(&bytes).expect("parse");
        let property = view.properties_for(view.root().expect("root")).iter()
            .find(|property| property.key == PropertyKey::Opacity).expect("opacity");
        assert_eq!(property.value, crate::sgbin::PropertyValueView::Conditional {
            signal: 0,
            value: Box::new(crate::sgbin::PropertyValueView::F32(0.5)),
        });
    }

    #[test]
    fn theme_token_refs_roundtrip_as_stringpool_descriptors() {
        let mut root = SceneNode::new(NodeKind::Col);
        root.set_property(Property {
            key: PropertyKey::Pad,
            value: PropertyValue::TokenRef(0),
            binding: BindingMode::Token,
        });
        let mut document = ResolvedDocument::new(root);
        document.theme.push(crate::ThemeToken {
            namespace: crate::ThemeNamespace::Space,
            name: "space_card".into(),
            value: PropertyValue::DimPair(4.0, 8.0),
        });
        let bytes = write_sgbin(&document).expect("write");
        let view = crate::sgbin::SceneGraphView::parse_zero_copy(&bytes).expect("parse");
        let property = view.properties_for(view.root().expect("root")).iter()
            .find(|property| property.key == PropertyKey::Pad).expect("pad");
        let crate::sgbin::PropertyValueView::TokenRef(token_index) = &property.value else {
            panic!("expected token reference");
        };
        assert_eq!(view.resolve_theme_token(*token_index),
            Some(crate::sgbin::PropertyValueView::DimPair(4.0, 8.0)));
        assert_eq!(view.theme_token_descriptors().count(), 1);
    }
}