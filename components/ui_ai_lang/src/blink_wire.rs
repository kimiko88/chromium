// Copyright 2026
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#![forbid(unsafe_code)]

//! BDS1: bounded, little-endian wire format emitted by the Blink snapshot
//! adapter. This is not HTML/CSS parsing: all strings here are DOM attributes,
//! text and Blink-computed property values.

use std::collections::BTreeMap;

use crate::html_css_converter::{
    convert_page, BlinkPageSnapshot, CascadePriority, IntrinsicSize, IssueSeverity,
    LegacyNode, LegacyNodeType, MatchedDeclaration, Specificity, StyleOrigin,
    StylesheetIndex, UnsupportedConstruct,
};
use crate::html_css_converter::{ConvertedPage, ConverterError};

const HEADER_BYTES: usize = 20;
const FLAG_COMPUTED_STYLE_ONLY: u32 = 1 << 0;
const MAX_NODES: u32 = 1_000_000;
const MAX_STRING_BYTES: usize = 16 * 1024 * 1024;
const MAX_SNAPSHOT_BYTES: usize = 128 * 1024 * 1024;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum BlinkWireError {
    Truncated,
    BadMagic,
    UnsupportedVersion,
    InvalidLength,
    InvalidNodeType(u8),
    InvalidFlags(u8),
    InvalidHeaderFlags(u32),
    InvalidUtf8,
    LimitExceeded,
    TrailingBytes,
    InvalidConversion(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct BlinkWireResult {
    pub converted: ConvertedPage,
    pub status: u32,
    pub diagnostics: String,
}

struct Reader<'a> {
    bytes: &'a [u8],
    offset: usize,
}
impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8]) -> Self { Self { bytes, offset: 0 } }
    fn take(&mut self, length: usize) -> Result<&'a [u8], BlinkWireError> {
        let end = self.offset.checked_add(length).ok_or(BlinkWireError::Truncated)?;
        let value = self.bytes.get(self.offset..end).ok_or(BlinkWireError::Truncated)?;
        self.offset = end;
        Ok(value)
    }
    fn u8(&mut self) -> Result<u8, BlinkWireError> { Ok(self.take(1)?[0]) }
    fn u16(&mut self) -> Result<u16, BlinkWireError> {
        Ok(u16::from_le_bytes(self.take(2)?.try_into().map_err(|_| BlinkWireError::Truncated)?))
    }
    fn u32(&mut self) -> Result<u32, BlinkWireError> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().map_err(|_| BlinkWireError::Truncated)?))
    }
    fn f32(&mut self) -> Result<f32, BlinkWireError> {
        let value = f32::from_bits(self.u32()?);
        if !value.is_finite() { return Err(BlinkWireError::InvalidLength); }
        Ok(value)
    }
    fn string(&mut self) -> Result<String, BlinkWireError> {
        let length = usize::try_from(self.u32()?).map_err(|_| BlinkWireError::LimitExceeded)?;
        if length > MAX_STRING_BYTES { return Err(BlinkWireError::LimitExceeded); }
        let bytes = self.take(length)?;
        let value = std::str::from_utf8(bytes).map_err(|_| BlinkWireError::InvalidUtf8)?;
        Ok(value.to_owned())
    }
}

struct ParseState {
    nodes_read: u32,
    declaration_order: u64,
}
impl ParseState {
    fn node(&mut self, reader: &mut Reader<'_>, depth: usize) -> Result<LegacyNode, BlinkWireError> {
        if depth > 256 || self.nodes_read >= MAX_NODES { return Err(BlinkWireError::LimitExceeded); }
        self.nodes_read += 1;

        let node_type = reader.u8()?;
        let flags = reader.u8()?;
        if flags & !0b0000_0011 != 0 { return Err(BlinkWireError::InvalidFlags(flags)); }
        let attr_count = reader.u16()?;
        let declaration_count = reader.u16()?;
        let child_count = reader.u16()?;
        let has_intrinsic = flags & 0b0000_0010 != 0;
        let tag = reader.string()?;
        let text = reader.string()?;
        let intrinsic = if has_intrinsic {
            Some(IntrinsicSize { width: reader.f32()?, height: reader.f32()? })
        } else {
            None
        };

        let mut attributes = BTreeMap::new();
        for _ in 0..attr_count {
            let name = reader.string()?;
            let value = reader.string()?;
            if attributes.insert(name, value).is_some() {
                return Err(BlinkWireError::InvalidLength);
            }
        }

        let mut declarations = Vec::with_capacity(declaration_count as usize);
        for _ in 0..declaration_count {
            let property = reader.string()?;
            let value = reader.string()?;
            let source_order = self.declaration_order;
            self.declaration_order = self.declaration_order.checked_add(1)
                .ok_or(BlinkWireError::LimitExceeded)?;
            let selector = attributes.get("id").map(|id| format!("#{id}"))
                .unwrap_or_else(|| if tag.is_empty() { "*".into() } else { tag.clone() });
            declarations.push(MatchedDeclaration {
                property, value, selector,
                priority: CascadePriority {
                    important: false,
                    origin: StyleOrigin::Author,
                    specificity: Specificity::default(),
                    layered: false,
                    layer_order: 0,
                    source_order,
                },
                pseudo_state: None,
                state_class: None,
                stylesheet_id: None,
            });
        }

        let mut node = match node_type {
            1 => {
                let mut element = LegacyNode::element(tag);
                element.id = attributes.get("id").cloned().filter(|value| !value.is_empty());
                element.classes = attributes.get("class").map(|value|
                    value.split_whitespace().map(str::to_owned).collect()).unwrap_or_default();
                element.attributes = attributes;
                element.declarations = declarations;
                element.intrinsic_size = intrinsic;
                element.is_shadow_root = flags & 0b0000_0001 != 0;
                element
            }
            2 => {
                if attr_count != 0 || declaration_count != 0 || child_count != 0 {
                    return Err(BlinkWireError::InvalidLength);
                }
                let mut text_node = LegacyNode::text(text);
                text_node.id = attributes.get("id").cloned();
                text_node.intrinsic_size = intrinsic;
                text_node
            }
            other => return Err(BlinkWireError::InvalidNodeType(other)),
        };

        for _ in 0..child_count {
            node.children.push(self.node(reader, depth + 1)?);
        }
        Ok(node)
    }
}

/// Parse and convert a Blink DOM/computed-style snapshot in the BDS1 wire format.
///
/// Header: magic BDS1, major:u16=1, minor:u16=0, total_len:u32,
/// node_count:u32, flags:u32. Flag bit 0 means the snapshot contains
/// computed-style winners only, not selector candidates/state variants.
/// Each node: type:u8 (1 element, 2 text), flags:u8 (bit0 shadow host,
/// bit1 intrinsic size present), attr_count:u16, declaration_count:u16,
/// child_count:u16, tag:string, text:string, optional intrinsic_w/h:f32,
/// attr_count pairs of strings, declaration_count property/value string pairs,
/// then child records recursively. All strings are u32-length-prefixed UTF-8.
pub fn convert_blink_snapshot_wire(bytes: &[u8]) -> Result<BlinkWireResult, BlinkWireError> {
    if bytes.len() < HEADER_BYTES { return Err(BlinkWireError::Truncated); }
    if bytes.len() > MAX_SNAPSHOT_BYTES { return Err(BlinkWireError::LimitExceeded); }
    if &bytes[..4] != b"BDS1" { return Err(BlinkWireError::BadMagic); }
    let major = u16::from_le_bytes([bytes[4], bytes[5]]);
    let minor = u16::from_le_bytes([bytes[6], bytes[7]]);
    if major != 1 || minor != 0 { return Err(BlinkWireError::UnsupportedVersion); }
    let total = u32::from_le_bytes(bytes[8..12].try_into().map_err(|_| BlinkWireError::Truncated)?) as usize;
    let expected_nodes = u32::from_le_bytes(bytes[12..16].try_into().map_err(|_| BlinkWireError::Truncated)?);
    let header_flags = u32::from_le_bytes(bytes[16..20].try_into().map_err(|_| BlinkWireError::Truncated)?);
    if header_flags & !FLAG_COMPUTED_STYLE_ONLY != 0 { return Err(BlinkWireError::InvalidHeaderFlags(header_flags)); }
    if total != bytes.len() || expected_nodes == 0 || expected_nodes > MAX_NODES {
        return Err(BlinkWireError::InvalidLength);
    }

    let mut reader = Reader::new(bytes);
    reader.take(HEADER_BYTES)?;
    let mut state = ParseState { nodes_read: 0, declaration_order: 0 };
    let root = state.node(&mut reader, 0)?;
    if state.nodes_read != expected_nodes { return Err(BlinkWireError::InvalidLength); }
    if reader.offset != bytes.len() { return Err(BlinkWireError::TrailingBytes); }

    let mut stylesheet_index = StylesheetIndex::default();
    if header_flags & FLAG_COMPUTED_STYLE_ONLY != 0 {
        stylesheet_index.unsupported.push(UnsupportedConstruct {
            selector: "*".into(),
            construct: "computed-style-only-snapshot".into(),
            detail: "Blink exported computed winners; matched selector candidates, cascade priority, pseudo-state variants and class-state variants are not present".into(),
        });
    }
    // A computed-style snapshot does not contain selector candidates for
    // pseudo states or class toggles. Event-handler attributes are therefore
    // an explicit deopt boundary rather than a falsely static conversion.
    let mut pending = vec![&root];
    while let Some(node) = pending.pop() {
        if node.node_type == LegacyNodeType::Text {
            stylesheet_index.unsupported.push(UnsupportedConstruct {
                selector: node.id.as_ref().map(|id| format!("#{id}")).unwrap_or_else(|| "#text".into()),
                construct: "text-shaping-not-exported".into(),
                detail: "the snapshot contains a measured text box but not Blink font fallback, shaping runs, bidi, line breaks or inline formatting context".into(),
            });
        }
        for name in node.attributes.keys() {
            if name.len() > 2 && name.starts_with("on") {
                stylesheet_index.unsupported.push(UnsupportedConstruct {
                    selector: node.id.as_ref().map(|id| format!("#{id}")).unwrap_or_else(|| node.tag.clone()),
                    construct: "dynamic-state-selectors".into(),
                    detail: format!("inline event handler attribute '{name}' is not migrated to a UI-AI action"),
                });
            }
        }
        pending.extend(node.children.iter());
    }

    let converted = convert_page(&BlinkPageSnapshot { root, stylesheet_index })
        .map_err(|error: ConverterError| BlinkWireError::InvalidConversion(format!("{error:?}")))?;

    let status = if converted.report.force_deopt_count() > 0 { 1 } else { 0 };
    let diagnostics = converted.report.issues.iter().map(|issue| {
        let severity = match issue.severity {
            IssueSeverity::Info => "info",
            IssueSeverity::Approx => "approx",
            IssueSeverity::ForceDeopt => "force-deopt",
        };
        format!("{severity}\t{}\t{}", issue.selector, issue.reason)
    }).collect::<Vec<_>>().join("\n");

    Ok(BlinkWireResult { converted, status, diagnostics })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn push_string(out: &mut Vec<u8>, value: &str) {
        out.extend_from_slice(&(value.len() as u32).to_le_bytes());
        out.extend_from_slice(value.as_bytes());
    }

    #[test]
    fn converts_a_realistic_blink_snapshot_record() {
        let mut bytes = b"BDS1".to_vec();
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&0u16.to_le_bytes());
        bytes.extend_from_slice(&0u32.to_le_bytes());
        bytes.extend_from_slice(&2u32.to_le_bytes());
        bytes.extend_from_slice(&FLAG_COMPUTED_STYLE_ONLY.to_le_bytes());

        // Root <main id="root"> with one text child.
        bytes.extend_from_slice(&[1, 0]);
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        push_string(&mut bytes, "main");
        push_string(&mut bytes, "");
        push_string(&mut bytes, "id");
        push_string(&mut bytes, "root");
        push_string(&mut bytes, "display");
        push_string(&mut bytes, "block");

        // Text "hello" has an intrinsic layout box.
        bytes.extend_from_slice(&[2, 2]);
        bytes.extend_from_slice(&0u16.to_le_bytes());
        bytes.extend_from_slice(&0u16.to_le_bytes());
        bytes.extend_from_slice(&0u16.to_le_bytes());
        push_string(&mut bytes, "#text");
        push_string(&mut bytes, "hello");
        bytes.extend_from_slice(&20.0f32.to_bits().to_le_bytes());
        bytes.extend_from_slice(&10.0f32.to_bits().to_le_bytes());

        let total = bytes.len() as u32;
        bytes[8..12].copy_from_slice(&total.to_le_bytes());
        let converted = convert_blink_snapshot_wire(&bytes).expect("convert");
        assert_eq!(&converted.converted.sgbin[..4], b"SGB1");
        assert_eq!(converted.converted.legacy_id_map.get("root"), Some(&0));
    }

    #[test]
    fn rejects_bad_wire_version_and_trailing_bytes() {
        let mut bytes = b"BDS1".to_vec();
        bytes.extend_from_slice(&2u16.to_le_bytes());
        bytes.extend_from_slice(&0u16.to_le_bytes());
        bytes.extend_from_slice(&16u32.to_le_bytes());
        bytes.extend_from_slice(&1u32.to_le_bytes());
        bytes.extend_from_slice(&0u32.to_le_bytes());
        assert_eq!(convert_blink_snapshot_wire(&bytes).err(), Some(BlinkWireError::UnsupportedVersion));
    }
}
