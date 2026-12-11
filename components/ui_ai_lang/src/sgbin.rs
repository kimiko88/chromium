// Copyright 2026
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#![forbid(unsafe_code)]

//! Validating, zero-copy SGBIN reader.
//!
//! The byte buffer remains borrowed for the lifetime of the view. Small index
//! vectors are materialized to make preorder traversal and child lookup O(1).

use std::collections::HashMap;

use crate::NodeKind;

const HEADER_BYTES: usize = 32;
const NODE_BYTES: usize = 32;
const PROP_BYTES: usize = 16;
const SIGNAL_BYTES: usize = 32;
const NONE_INDEX: u32 = u32::MAX;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SgbinParseError {
    Truncated,
    BadMagic,
    UnsupportedVersion(u16, u16),
    InvalidTotalLength,
    MisalignedSection,
    InvalidSectionOrder,
    InvalidStringPool,
    InvalidUtf8,
    InvalidSignalTable,
    InvalidPropertyTable,
    InvalidNodeArena,
    UnknownNodeKind(u16),
    UnknownPropertyKey(u16),
    InvalidValueTag(u16),
    InvalidBindingMode(u32),
    InvalidStringIndex(u32),
    InvalidSignalIndex(u32),
    InvalidPropertyRange,
    InvalidSubtreeSize,
    InvalidChildCount,
    InvalidThemeToken(u32),
    DuplicateNodeId,
    InvalidSignalValue,
    InvalidSignalString(u32),
}

fn slice(bytes: &[u8], start: usize, len: usize) -> Result<&[u8], SgbinParseError> {
    let end = start.checked_add(len).ok_or(SgbinParseError::Truncated)?;
    bytes.get(start..end).ok_or(SgbinParseError::Truncated)
}
fn u16_at(bytes: &[u8], offset: usize) -> Result<u16, SgbinParseError> {
    Ok(u16::from_le_bytes(slice(bytes, offset, 2)?.try_into().map_err(|_| SgbinParseError::Truncated)?))
}
fn u32_at(bytes: &[u8], offset: usize) -> Result<u32, SgbinParseError> {
    Ok(u32::from_le_bytes(slice(bytes, offset, 4)?.try_into().map_err(|_| SgbinParseError::Truncated)?))
}
fn f32_at(bytes: &[u8], offset: usize) -> Result<f32, SgbinParseError> {
    Ok(f32::from_bits(u32_at(bytes, offset)?))
}
fn decode_hex(value: &str) -> Option<Vec<u8>> {
    if value.len() % 2 != 0 { return None; }
    let mut output = Vec::with_capacity(value.len() / 2);
    for pair in value.as_bytes().chunks_exact(2) {
        let digit = |byte: u8| match byte {
            b'0'..=b'9' => Some(byte - b'0'),
            b'a'..=b'f' => Some(byte - b'a' + 10),
            b'A'..=b'F' => Some(byte - b'A' + 10),
            _ => None,
        };
        output.push((digit(pair[0])? << 4) | digit(pair[1])?);
    }
    Some(output)
}
fn parse_theme_descriptor<'a>(
    descriptor: &'a str,
    strings: &[&'a str],
    pool_index: u32,
) -> Result<PropertyValueView<'a>, SgbinParseError> {
    let prefix = "\u{1f}UIAI_THEME_V1|";
    let rest = descriptor.strip_prefix(prefix).ok_or(SgbinParseError::InvalidThemeToken(pool_index))?;
    let fields: Vec<&str> = rest.split('|').collect();
    if fields.len() != 4 { return Err(SgbinParseError::InvalidThemeToken(pool_index)); }
    let namespace = fields[0].parse::<u8>().map_err(|_| SgbinParseError::InvalidThemeToken(pool_index))?;
    if !(1..=6).contains(&namespace) { return Err(SgbinParseError::InvalidThemeToken(pool_index)); }
    let name = decode_hex(fields[1]).ok_or(SgbinParseError::InvalidThemeToken(pool_index))?;
    std::str::from_utf8(&name).map_err(|_| SgbinParseError::InvalidThemeToken(pool_index))?;
    let tag = fields[2].parse::<u16>().map_err(|_| SgbinParseError::InvalidThemeToken(pool_index))?;
    let payload_vec = decode_hex(fields[3]).ok_or(SgbinParseError::InvalidThemeToken(pool_index))?;
    let payload: [u8; 8] = payload_vec.try_into().map_err(|_| SgbinParseError::InvalidThemeToken(pool_index))?;
    let u32_value = u32::from_le_bytes(payload[..4].try_into().map_err(|_| SgbinParseError::InvalidThemeToken(pool_index))?);
    Ok(match tag {
        1 => {
            let value = f32::from_bits(u32_value);
            if !value.is_finite() { return Err(SgbinParseError::InvalidThemeToken(pool_index)); }
            PropertyValueView::F32(value)
        }
        4 => PropertyValueView::Rgba(u32_value),
        5 => {
            let first = f32::from_bits(u32_value);
            let second = f32::from_bits(u32::from_le_bytes(payload[4..8].try_into().map_err(|_| SgbinParseError::InvalidThemeToken(pool_index))?));
            if !first.is_finite() || !second.is_finite() {
                return Err(SgbinParseError::InvalidThemeToken(pool_index));
            }
            PropertyValueView::DimPair(first, second)
        }
        7 => PropertyValueView::TokenRef(u32_value),
        8 => PropertyValueView::StringRef(*strings.get(u32_value as usize)
            .ok_or(SgbinParseError::InvalidStringIndex(u32_value))?),
        _ => return Err(SgbinParseError::InvalidValueTag(tag)),
    })
}

#[derive(Clone, Debug, PartialEq)]
pub enum PropertyValueView<'a> {
    F32(f32),
    Rgba(u32),
    DimPair(f32, f32),
    TokenRef(u32),
    StringRef(&'a str),
    /// A property whose value is supplied by the signal table.
    SignalRef(u32),
    /// A boolean signal conditionally enables a static property value.
    Conditional { signal: u32, value: Box<PropertyValueView<'a>> },
}
#[derive(Clone, Debug, PartialEq)]
pub struct PropertyView<'a> {
    pub key: crate::PropertyKey,
    pub binding_mode: u32,
    pub value: PropertyValueView<'a>,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SignalView<'a> {
    pub kind: u8,
    pub easing: u8,
    pub source_signal: u32,
    pub params: [f32; 3],
    pub current_value: f32,
    pub string_value: Option<&'a str>,
}
#[derive(Clone, Debug, PartialEq)]
pub struct NodeView<'a> {
    pub kind: NodeKind,
    pub flags: u16,
    pub prop_start: u32,
    pub prop_count: u16,
    pub children: Vec<usize>,
    pub subtree_bytes: u32,
    pub payload: Option<&'a str>,
    pub signal_bind_idx: Option<u32>,
}

/// An immutable view over validated SGBIN bytes.
pub struct SceneGraphView<'a> {
    bytes: &'a [u8],
    nodes: Vec<NodeView<'a>>,
    properties: Vec<PropertyView<'a>>,
    signals: Vec<SignalView<'a>>,
    strings: Vec<&'a str>,
    theme_values: HashMap<u32, PropertyValueView<'a>>,
}

impl<'a> SceneGraphView<'a> {
    pub fn parse_zero_copy(bytes: &'a [u8]) -> Result<Self, SgbinParseError> {
        if bytes.len() < HEADER_BYTES { return Err(SgbinParseError::Truncated); }
        if &bytes[..4] != b"SGB1" { return Err(SgbinParseError::BadMagic); }
        let major = u16_at(bytes, 4)?;
        let minor = u16_at(bytes, 6)?;
        if major != 1 || minor != 0 { return Err(SgbinParseError::UnsupportedVersion(major, minor)); }

        let root_offset = u32_at(bytes, 12)? as usize;
        let string_offset = u32_at(bytes, 16)? as usize;
        let signal_offset = u32_at(bytes, 20)? as usize;
        let prop_offset = u32_at(bytes, 24)? as usize;
        let total = u32_at(bytes, 28)? as usize;
        if total != bytes.len() || total < HEADER_BYTES { return Err(SgbinParseError::InvalidTotalLength); }
        if [root_offset, string_offset, signal_offset, prop_offset].iter().any(|offset| offset % 8 != 0) {
            return Err(SgbinParseError::MisalignedSection);
        }
        if string_offset != HEADER_BYTES || string_offset > signal_offset ||
            signal_offset > prop_offset || prop_offset > root_offset || root_offset > total {
            return Err(SgbinParseError::InvalidSectionOrder);
        }

        // Decode the string index without copying the UTF-8 data.
        let string_count = u32_at(bytes, string_offset)? as usize;
        let table_start = string_offset.checked_add(8).ok_or(SgbinParseError::InvalidStringPool)?;
        let table_bytes = string_count.checked_mul(8).ok_or(SgbinParseError::InvalidStringPool)?;
        let table_end = table_start.checked_add(table_bytes).ok_or(SgbinParseError::InvalidStringPool)?;
        if table_end > signal_offset { return Err(SgbinParseError::InvalidStringPool); }
        let mut strings = Vec::with_capacity(string_count);
        for index in 0..string_count {
            let entry = table_start + index * 8;
            let relative = u32_at(bytes, entry)? as usize;
            let len = u32_at(bytes, entry + 4)? as usize;
            let absolute = string_offset.checked_add(relative).ok_or(SgbinParseError::InvalidStringPool)?;
            if absolute < table_end || absolute.checked_add(len).ok_or(SgbinParseError::InvalidStringPool)? > signal_offset {
                return Err(SgbinParseError::InvalidStringPool);
            }
            let value = std::str::from_utf8(slice(bytes, absolute, len)?).map_err(|_| SgbinParseError::InvalidUtf8)?;
            strings.push(value);
        }

        let mut theme_values = HashMap::new();
        for (pool_index, descriptor) in strings.iter().enumerate() {
            if descriptor.starts_with("\u{1f}UIAI_THEME_V1|") {
                let index = u32::try_from(pool_index).map_err(|_| SgbinParseError::InvalidThemeToken(u32::MAX))?;
                let value = parse_theme_descriptor(descriptor, &strings, index)?;
                theme_values.insert(index, value);
            }
        }

        // Table counts are derived from adjacent header offsets; no hidden count field exists.
        let signal_bytes = prop_offset - signal_offset;
        if signal_bytes % SIGNAL_BYTES != 0 { return Err(SgbinParseError::InvalidSignalTable); }
        let signal_count = signal_bytes / SIGNAL_BYTES;
        let mut signal_string_values: HashMap<u32, &'a str> = HashMap::new();
        for descriptor in &strings {
            let Some(rest) = descriptor.strip_prefix("\u{1f}UIAI_SIGNAL_STRING_V1|") else { continue; };
            let fields: Vec<&str> = rest.split('|').collect();
            if fields.len() != 2 {
                return Err(SgbinParseError::InvalidSignalString(u32::MAX));
            }
            let signal_index = fields[0].parse::<u32>()
                .map_err(|_| SgbinParseError::InvalidSignalString(u32::MAX))?;
            let value_index = fields[1].parse::<u32>()
                .map_err(|_| SgbinParseError::InvalidSignalString(signal_index))?;
            if signal_index as usize >= signal_count {
                return Err(SgbinParseError::InvalidSignalString(signal_index));
            }
            let value = *strings.get(value_index as usize)
                .ok_or(SgbinParseError::InvalidStringIndex(value_index))?;
            if signal_string_values.insert(signal_index, value).is_some() {
                return Err(SgbinParseError::InvalidSignalString(signal_index));
            }
        }

        let mut signals = Vec::with_capacity(signal_count);
        for index in 0..signal_count {
            let offset = signal_offset + index * SIGNAL_BYTES;
            let kind = bytes[offset];
            let easing = bytes[offset + 1];
            if !(1..=3).contains(&kind) || easing > 2 { return Err(SgbinParseError::InvalidSignalTable); }
            let params = [f32_at(bytes, offset + 8)?, f32_at(bytes, offset + 12)?, f32_at(bytes, offset + 16)?];
            let current_value = f32_at(bytes, offset + 20)?;
            if params.iter().any(|value| !value.is_finite()) || !current_value.is_finite() ||
                (kind == 1 && current_value != 0.0 && current_value != 1.0) {
                return Err(SgbinParseError::InvalidSignalValue);
            }
            let string_value = if kind == 3 {
                if current_value != 0.0 {
                    return Err(SgbinParseError::InvalidSignalValue);
                }
                Some(signal_string_values.remove(&(index as u32))
                    .ok_or(SgbinParseError::InvalidSignalString(index as u32))?)
            } else {
                if signal_string_values.contains_key(&(index as u32)) {
                    return Err(SgbinParseError::InvalidSignalString(index as u32));
                }
                None
            };
            signals.push(SignalView {
                kind, easing, source_signal: u32_at(bytes, offset + 4)?,
                params, current_value, string_value,
            });
        }

        if let Some((index, _)) = signal_string_values.into_iter().next() {
            return Err(SgbinParseError::InvalidSignalString(index));
        }

        let prop_bytes = root_offset - prop_offset;
        if prop_bytes % PROP_BYTES != 0 { return Err(SgbinParseError::InvalidPropertyTable); }
        let prop_count = prop_bytes / PROP_BYTES;
        let mut raw_props = Vec::with_capacity(prop_count);
        for index in 0..prop_count {
            let offset = prop_offset + index * PROP_BYTES;
            let raw_key = u16_at(bytes, offset)?;
            let key = crate::PropertyKey::from_raw(raw_key).ok_or(SgbinParseError::UnknownPropertyKey(raw_key))?;
            let tag = u16_at(bytes, offset + 2)?;
            let binding_mode = u32_at(bytes, offset + 4)?;
            if binding_mode > 2 { return Err(SgbinParseError::InvalidBindingMode(binding_mode)); }
            if !matches!(tag, 1 | 4 | 5 | 7 | 8) {
                return Err(SgbinParseError::InvalidValueTag(tag));
            }
            let raw = slice(bytes, offset + 8, 8)?;
            let value = if binding_mode == 1 {
                let signal_index = u32::from_le_bytes(raw[..4].try_into().map_err(|_| SgbinParseError::Truncated)?);
                let signal = signals.get(signal_index as usize)
                    .ok_or(SgbinParseError::InvalidSignalIndex(signal_index))?;
                match signal.kind {
                    1 => {
                        let payload = &raw[4..8];
                        let conditional_value = match tag {
                            1 => {
                                let value = f32::from_bits(u32::from_le_bytes(payload.try_into().map_err(|_| SgbinParseError::Truncated)?));
                                if !value.is_finite() { return Err(SgbinParseError::InvalidPropertyTable); }
                                PropertyValueView::F32(value)
                            }
                            4 => PropertyValueView::Rgba(u32::from_le_bytes(payload.try_into().map_err(|_| SgbinParseError::Truncated)?)),
                            7 => {
                                let token = u32::from_le_bytes(payload.try_into().map_err(|_| SgbinParseError::Truncated)?);
                                if !theme_values.contains_key(&token) { return Err(SgbinParseError::InvalidThemeToken(token)); }
                                PropertyValueView::TokenRef(token)
                            }
                            8 => {
                                let string = u32::from_le_bytes(payload.try_into().map_err(|_| SgbinParseError::Truncated)?);
                                PropertyValueView::StringRef(*strings.get(string as usize)
                                    .ok_or(SgbinParseError::InvalidStringIndex(string))?)
                            }
                            _ => return Err(SgbinParseError::InvalidValueTag(tag)),
                        };
                        PropertyValueView::Conditional {
                            signal: signal_index,
                            value: Box::new(conditional_value),
                        }
                    }
                    2 => {
                        if tag != 1 { return Err(SgbinParseError::InvalidValueTag(tag)); }
                        PropertyValueView::SignalRef(signal_index)
                    }
                    _ => return Err(SgbinParseError::InvalidSignalTable),
                }
            } else {
                match tag {
                    1 => {
                        let value = f32::from_bits(u32::from_le_bytes(raw[..4].try_into().map_err(|_| SgbinParseError::Truncated)?));
                        if !value.is_finite() { return Err(SgbinParseError::InvalidPropertyTable); }
                        PropertyValueView::F32(value)
                    }
                    4 => PropertyValueView::Rgba(u32::from_le_bytes(raw[..4].try_into().map_err(|_| SgbinParseError::Truncated)?)),
                    5 => {
                        let first = f32::from_bits(u32::from_le_bytes(raw[..4].try_into().map_err(|_| SgbinParseError::Truncated)?));
                        let second = f32::from_bits(u32::from_le_bytes(raw[4..8].try_into().map_err(|_| SgbinParseError::Truncated)?));
                        if !first.is_finite() || !second.is_finite() { return Err(SgbinParseError::InvalidPropertyTable); }
                        PropertyValueView::DimPair(first, second)
                    }
                    7 => {
                        let token = u32::from_le_bytes(raw[..4].try_into().map_err(|_| SgbinParseError::Truncated)?);
                        if binding_mode != 2 || !theme_values.contains_key(&token) {
                            return Err(SgbinParseError::InvalidThemeToken(token));
                        }
                        PropertyValueView::TokenRef(token)
                    }
                    8 => {
                        if binding_mode != 0 { return Err(SgbinParseError::InvalidBindingMode(binding_mode)); }
                        let string = u32::from_le_bytes(raw[..4].try_into().map_err(|_| SgbinParseError::Truncated)?);
                        PropertyValueView::StringRef(*strings.get(string as usize).ok_or(SgbinParseError::InvalidStringIndex(string))?)
                    }
                    _ => return Err(SgbinParseError::InvalidValueTag(tag)),
                }
            };
            if binding_mode == 2 && tag != 7 { return Err(SgbinParseError::InvalidBindingMode(binding_mode)); }
            raw_props.push(PropertyView { key, binding_mode, value });
        }

        let arena_bytes = total - root_offset;
        if arena_bytes == 0 || arena_bytes % NODE_BYTES != 0 { return Err(SgbinParseError::InvalidNodeArena); }
        let node_count = arena_bytes / NODE_BYTES;
        let mut raw_nodes = Vec::with_capacity(node_count);
        for index in 0..node_count {
            let offset = root_offset + index * NODE_BYTES;
            let raw_kind = u16_at(bytes, offset)?;
            let kind = NodeKind::from_raw(raw_kind).ok_or(SgbinParseError::UnknownNodeKind(raw_kind))?;
            let flags = u16_at(bytes, offset + 2)?;
            let prop_start = u32_at(bytes, offset + 4)?;
            let node_prop_count = u16_at(bytes, offset + 8)?;
            let child_count = u32_at(bytes, offset + 12)? as usize;
            let subtree_bytes = u32_at(bytes, offset + 16)?;
            let payload_index = u32_at(bytes, offset + 20)?;
            let signal_index = u32_at(bytes, offset + 24)?;
            let prop_end = (prop_start as usize).checked_add(node_prop_count as usize)
                .ok_or(SgbinParseError::InvalidPropertyRange)?;
            if prop_end > raw_props.len() { return Err(SgbinParseError::InvalidPropertyRange); }
            if subtree_bytes < NODE_BYTES as u32 || subtree_bytes % NODE_BYTES as u32 != 0 ||
                subtree_bytes as usize > arena_bytes - index * NODE_BYTES {
                return Err(SgbinParseError::InvalidSubtreeSize);
            }
            let payload = if payload_index == NONE_INDEX { None } else {
                Some(*strings.get(payload_index as usize).ok_or(SgbinParseError::InvalidStringIndex(payload_index))?)
            };
            let signal_bind_idx = if signal_index == NONE_INDEX { None } else {
                if signal_index as usize >= signal_count { return Err(SgbinParseError::InvalidSignalIndex(signal_index)); }
                Some(signal_index)
            };
            raw_nodes.push((kind, flags, prop_start, node_prop_count, child_count, subtree_bytes, payload, signal_bind_idx));
        }

        if raw_nodes[0].5 as usize != arena_bytes { return Err(SgbinParseError::InvalidSubtreeSize); }
        let mut expected_prop_start = 0usize;
        for raw_node in &raw_nodes {
            if raw_node.2 as usize != expected_prop_start {
                return Err(SgbinParseError::InvalidPropertyRange);
            }
            expected_prop_start = expected_prop_start.checked_add(raw_node.3 as usize)
                .ok_or(SgbinParseError::InvalidPropertyRange)?;
        }
        if expected_prop_start != raw_props.len() {
            return Err(SgbinParseError::InvalidPropertyRange);
        }
        let mut ids = std::collections::BTreeSet::new();
        for raw_node in &raw_nodes {
            let start = raw_node.2 as usize;
            let end = start + raw_node.3 as usize;
            let mut node_id_count = 0usize;
            for property in &raw_props[start..end] {
                if property.key == crate::PropertyKey::NodeId {
                    node_id_count += 1;
                    match &property.value {
                        PropertyValueView::StringRef(id) if !id.trim().is_empty() && ids.insert(*id) => {}
                        _ => return Err(SgbinParseError::DuplicateNodeId),
                    }
                }
            }
            if node_id_count > 1 { return Err(SgbinParseError::DuplicateNodeId); }
        }
        let mut nodes = Vec::with_capacity(node_count);
        for index in 0..node_count {
            let (kind, flags, prop_start, prop_count, child_count, subtree_bytes, payload, signal_bind_idx) = raw_nodes[index];
            if child_count > node_count.saturating_sub(index + 1) {
                return Err(SgbinParseError::InvalidChildCount);
            }
            let mut children = Vec::with_capacity(child_count);
            let mut cursor = index + 1;
            for _ in 0..child_count {
                if cursor >= node_count { return Err(SgbinParseError::InvalidChildCount); }
                children.push(cursor);
                let child_bytes = raw_nodes[cursor].5 as usize;
                if child_bytes % NODE_BYTES != 0 { return Err(SgbinParseError::InvalidSubtreeSize); }
                cursor = cursor.checked_add(child_bytes / NODE_BYTES).ok_or(SgbinParseError::InvalidChildCount)?;
            }
            if cursor.checked_sub(index).and_then(|count| count.checked_mul(NODE_BYTES)) != Some(subtree_bytes as usize) {
                return Err(SgbinParseError::InvalidSubtreeSize);
            }
            nodes.push(NodeView { kind, flags, prop_start, prop_count, children, subtree_bytes, payload, signal_bind_idx });
        }

        Ok(Self { bytes, nodes, properties: raw_props, signals, strings, theme_values })
    }

    pub fn bytes(&self) -> &'a [u8] { self.bytes }
    pub fn nodes(&self) -> &[NodeView<'a>] { &self.nodes }
    pub fn root(&self) -> Option<&NodeView<'a>> { self.nodes.first() }
    pub fn node(&self, index: usize) -> Option<&NodeView<'a>> { self.nodes.get(index) }
    pub fn properties(&self) -> &[PropertyView<'a>] { &self.properties }
    pub fn properties_for(&self, node: &NodeView<'a>) -> &[PropertyView<'a>] {
        let start = node.prop_start as usize;
        let Some(end) = start.checked_add(node.prop_count as usize) else { return &[]; };
        self.properties.get(start..end).unwrap_or(&[])
    }

    pub fn node_id(&self, node: &NodeView<'a>) -> Option<&'a str> {
        self.properties_for(node).iter().find_map(|property| {
            if property.key == crate::PropertyKey::NodeId {
                match &property.value {
                    PropertyValueView::StringRef(value) => Some(*value),
                    _ => None,
                }
            } else { None }
        })
    }
    pub fn signals(&self) -> &[SignalView<'a>] { &self.signals }
    pub fn strings(&self) -> &[&'a str] { &self.strings }

    /// Resolve a TokenRef payload (which is a StringPool index) to its typed value.
    pub fn resolve_theme_token(&self, pool_index: u32) -> Option<PropertyValueView<'a>> {
        self.theme_values.get(&pool_index).cloned()
    }

    /// Reserved StringPool records carrying the SGBIN v1 theme extension.
    /// Each descriptor has the form: US + UIAI_THEME_V1|namespace|name_hex|tag|payload_hex.
    pub fn theme_token_descriptors(&self) -> impl Iterator<Item = (u32, &'a str)> + '_ {
        self.strings.iter().enumerate().filter_map(|(index, value)| {
            value.starts_with("\u{1f}UIAI_THEME_V1|")
                .then_some((index as u32, *value))
        })
    }
}

#[cfg(test)]
mod tests {
    use crate::{NodeKind, ResolvedDocument, SceneNode};
    use crate::sgbin_writer::write_sgbin;
    use super::*;

    #[test]
    fn rejects_bad_magic_and_truncated_header() {
        assert_eq!(SceneGraphView::parse_zero_copy(&[0; 8]).err(), Some(SgbinParseError::Truncated));
        let mut bytes = vec![0; HEADER_BYTES];
        assert_eq!(SceneGraphView::parse_zero_copy(&bytes).err(), Some(SgbinParseError::BadMagic));
        bytes[..4].copy_from_slice(b"SGB1");
    }

    #[test]
    fn parsed_view_borrows_original_buffer_and_indexes_children() {
        let mut root = SceneNode::new(NodeKind::Col);
        root.children.push(SceneNode::new(NodeKind::Text).with_payload("snapshot"));
        let bytes = write_sgbin(&ResolvedDocument::new(root)).expect("write");
        let view = SceneGraphView::parse_zero_copy(&bytes).expect("parse");
        assert_eq!(view.bytes().as_ptr(), bytes.as_ptr());
        assert_eq!(view.nodes().len(), 2);
        assert_eq!(view.root().expect("root").children, vec![1]);
        assert_eq!(view.node(1).expect("child").payload, Some("snapshot"));
    }
}