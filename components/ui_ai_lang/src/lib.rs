// Copyright 2026
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#![forbid(unsafe_code)]

//! AI-native scene graph primitives and the safe SGBIN conversion pipeline.
//! DOM parsing, stylesheet loading and CSS matching are intentionally delegated
//! to Blink; this crate consumes snapshots exported by Chromium's style engine.

pub mod blink_wire;
pub mod chromium_bridge;
pub mod html_css_converter;
pub mod hybrid_scene;
pub mod js_bridge;
pub mod layout;
pub mod parser;
pub mod paint_emitter;
pub mod projections;
pub mod sgbin;
pub mod sgbin_writer;

use std::collections::BTreeSet;

pub use parser::{check, parse, parse_and_check, FrontendError, ParseError, ParsedDocument, TypeError};
use std::fmt::Write as _;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u16)]
pub enum NodeKind {
    Box = 1, Row = 2, Col = 3, Flex = 4, Grid = 5, Stack = 6, Pin = 7,
    Layer = 8, Transform = 9, Clip = 10, Effect = 11, Interact = 12,
    Text = 13, Rich = 14, Button = 15, Input = 16, Image = 17,
    Vector = 18, Path = 19, Spacer = 20, Form = 21, Prose = 22,
    Link = 23, Run = 24,
}
impl NodeKind {
    pub fn from_raw(value: u16) -> Option<Self> {
        Some(match value {
            1 => Self::Box, 2 => Self::Row, 3 => Self::Col, 4 => Self::Flex,
            5 => Self::Grid, 6 => Self::Stack, 7 => Self::Pin, 8 => Self::Layer,
            9 => Self::Transform, 10 => Self::Clip, 11 => Self::Effect,
            12 => Self::Interact, 13 => Self::Text, 14 => Self::Rich,
            15 => Self::Button, 16 => Self::Input, 17 => Self::Image,
            18 => Self::Vector, 19 => Self::Path, 20 => Self::Spacer,
            21 => Self::Form, 22 => Self::Prose, 23 => Self::Link, 24 => Self::Run,
            _ => return None,
        })
    }
    pub const fn source_name(self) -> &'static str {
        match self {
            Self::Box => "box", Self::Row => "row", Self::Col => "col", Self::Flex => "flex",
            Self::Grid => "grid", Self::Stack => "stack", Self::Pin => "pin", Self::Layer => "layer",
            Self::Transform => "transform", Self::Clip => "clip", Self::Effect => "effect",
            Self::Interact => "interact", Self::Text => "text", Self::Rich => "rich",
            Self::Button => "btn", Self::Input => "input", Self::Image => "img",
            Self::Vector => "vector", Self::Path => "path", Self::Spacer => "spacer",
            Self::Form => "form", Self::Prose => "prose", Self::Link => "link", Self::Run => "run",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
#[repr(u16)]
pub enum PropertyKey {
    Width = 1, Height = 2, MinWidth = 3, MaxWidth = 4, MinHeight = 5,
    MaxHeight = 6, Grow = 7, Shrink = 8, Pack = 9, Align = 10, Gap = 11,
    Pad = 12, Background = 13, Radius = 14, Border = 15, Opacity = 16,
    Z = 17, TranslateX = 18, TranslateY = 19, Rotate = 20, Scale = 21,
    Clip = 22, Color = 23, FontSize = 24, FontWeight = 25, TextAlign = 26,
    Lines = 27, Action = 28, Disabled = 29, Name = 30, InputKind = 31,
    Placeholder = 32, Required = 33, Alt = 34, Fit = 35, SvgWidth = 36,
    SvgHeight = 37, ViewWidth = 38, ViewHeight = 39, PathData = 40,
    Direction = 41, IntrinsicWidth = 42, IntrinsicHeight = 43, Anchor = 44,
    OffsetX = 45, OffsetY = 46, Shadow = 47, NodeId = 48,
    GridColumns = 49, GridRows = 50, Role = 51, BackdropBlur = 52, FormMethod = 53,
    ColumnGap = 54, RowGap = 55, TraitUse = 56, Condition = 57, Source = 58, TextAs = 59, Offset = 60, View = 61, SpacerMin = 62, Blend = 63, OnClick = 64, OnHover = 65, LegacyAttribute = 66, Display = 67,
}
impl PropertyKey {
    pub fn from_raw(value: u16) -> Option<Self> {
        Some(match value {
            1 => Self::Width, 2 => Self::Height, 3 => Self::MinWidth, 4 => Self::MaxWidth,
            5 => Self::MinHeight, 6 => Self::MaxHeight, 7 => Self::Grow, 8 => Self::Shrink,
            9 => Self::Pack, 10 => Self::Align, 11 => Self::Gap, 12 => Self::Pad,
            13 => Self::Background, 14 => Self::Radius, 15 => Self::Border, 16 => Self::Opacity,
            17 => Self::Z, 18 => Self::TranslateX, 19 => Self::TranslateY, 20 => Self::Rotate,
            21 => Self::Scale, 22 => Self::Clip, 23 => Self::Color, 24 => Self::FontSize,
            25 => Self::FontWeight, 26 => Self::TextAlign, 27 => Self::Lines, 28 => Self::Action,
            29 => Self::Disabled, 30 => Self::Name, 31 => Self::InputKind, 32 => Self::Placeholder,
            33 => Self::Required, 34 => Self::Alt, 35 => Self::Fit, 36 => Self::SvgWidth,
            37 => Self::SvgHeight, 38 => Self::ViewWidth, 39 => Self::ViewHeight, 40 => Self::PathData,
            41 => Self::Direction, 42 => Self::IntrinsicWidth, 43 => Self::IntrinsicHeight,
            44 => Self::Anchor, 45 => Self::OffsetX, 46 => Self::OffsetY, 47 => Self::Shadow,
            48 => Self::NodeId, 49 => Self::GridColumns, 50 => Self::GridRows,
            51 => Self::Role, 52 => Self::BackdropBlur, 53 => Self::FormMethod,
            54 => Self::ColumnGap, 55 => Self::RowGap,
            56 => Self::TraitUse, 57 => Self::Condition, 58 => Self::Source, 59 => Self::TextAs,
            60 => Self::Offset, 61 => Self::View, 62 => Self::SpacerMin, 63 => Self::Blend,
            64 => Self::OnClick, 65 => Self::OnHover, 66 => Self::LegacyAttribute, 67 => Self::Display,
            _ => return None,
        })
    }
    pub const fn source_name(self) -> &'static str {
        match self {
            Self::Width => "w", Self::Height => "h", Self::MinWidth => "min_w",
            Self::MaxWidth => "max_w", Self::MinHeight => "min_h", Self::MaxHeight => "max_h",
            Self::Grow => "grow", Self::Shrink => "shrink", Self::Pack => "pack",
            Self::Align => "align", Self::Gap => "gap", Self::Pad => "pad",
            Self::Background => "bg", Self::Radius => "radius", Self::Border => "border",
            Self::Opacity => "opacity", Self::Z => "z", Self::TranslateX => "translate_x",
            Self::TranslateY => "translate_y", Self::Rotate => "rotate", Self::Scale => "scale",
            Self::Clip => "clip", Self::Color => "color", Self::FontSize => "size",
            Self::FontWeight => "weight", Self::TextAlign => "text_align", Self::Lines => "lines",
            Self::Action => "action", Self::Disabled => "disabled", Self::Name => "name",
            Self::InputKind => "kind", Self::Placeholder => "placeholder", Self::Required => "required",
            Self::Alt => "alt", Self::Fit => "fit", Self::SvgWidth => "svg_w",
            Self::SvgHeight => "svg_h", Self::ViewWidth => "view_w", Self::ViewHeight => "view_h",
            Self::PathData => "d", Self::Direction => "dir", Self::IntrinsicWidth => "intrinsic_w",
            Self::IntrinsicHeight => "intrinsic_h", Self::Anchor => "anchor", Self::OffsetX => "offset_x",
            Self::OffsetY => "offset_y", Self::Shadow => "shadow", Self::NodeId => "id",
            Self::GridColumns => "cols", Self::GridRows => "rows", Self::Role => "as",
            Self::BackdropBlur => "blur_backdrop", Self::FormMethod => "method",
            Self::ColumnGap => "column_gap", Self::RowGap => "row_gap",
            Self::TraitUse => "use", Self::Condition => "condition", Self::Source => "src", Self::TextAs => "as", Self::Offset => "offset", Self::View => "view", Self::SpacerMin => "min",
            Self::Blend => "blend", Self::OnClick => "on_click", Self::OnHover => "on_hover",
            Self::LegacyAttribute => "legacy_attribute", Self::Display => "display",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum PropertyValue { F32(f32), Rgba(u32), DimPair(f32, f32), TokenRef(u32), String(String) }

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum BindingMode { #[default] Literal, Signal(u32), Token }

#[derive(Clone, Debug, PartialEq)]
pub struct Property { pub key: PropertyKey, pub value: PropertyValue, pub binding: BindingMode }
impl Property {
    pub fn literal(key: PropertyKey, value: PropertyValue) -> Self {
        Self { key, value, binding: BindingMode::Literal }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct SceneNode {
    pub kind: NodeKind,
    pub id: Option<String>,
    /// Text content, action name, image URL, or SVG path data, according to kind.
    pub payload: Option<String>,
    pub props: Vec<Property>,
    pub children: Vec<SceneNode>,
}
impl SceneNode {
    pub fn new(kind: NodeKind) -> Self {
        Self { kind, id: None, payload: None, props: Vec::new(), children: Vec::new() }
    }
    pub fn with_payload(mut self, payload: impl Into<String>) -> Self {
        self.payload = Some(payload.into()); self
    }
    pub fn property(&self, key: PropertyKey) -> Option<&Property> {
        self.props.iter().find(|prop| prop.key == key)
    }
    pub fn set_property(&mut self, property: Property) {
        if let Some(existing) = self.props.iter_mut().find(|item| item.key == property.key) {
            *existing = property;
        } else { self.props.push(property); }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SignalKind { Bool = 1, F32 = 2, String = 3 }
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EasingFunction { Linear = 0, Spring = 1, Tween = 2 }
#[derive(Clone, Debug, PartialEq)]
pub struct Signal {
    pub kind: SignalKind, pub easing: EasingFunction, pub source_signal: u32,
    pub params: [f32; 3], pub current_value: f32,
    /// Present only for string signals. SGBIN v1 does not yet have a field
    /// that can losslessly store this value.
    pub string_value: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ThemeNamespace { Color, Radius, Space, Size, Shadow, Number }
impl ThemeNamespace {
    pub const fn source_name(self) -> &'static str {
        match self {
            Self::Color => "color", Self::Radius => "radius", Self::Space => "space",
            Self::Size => "size", Self::Shadow => "shadow", Self::Number => "num",
        }
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct ThemeToken { pub namespace: ThemeNamespace, pub name: String, pub value: PropertyValue }

#[derive(Clone, Debug, PartialEq)]
pub struct ResolvedDocument { pub root: SceneNode, pub theme: Vec<ThemeToken>, pub signals: Vec<Signal> }
impl ResolvedDocument {
    pub fn new(root: SceneNode) -> Self { Self { root, theme: Vec::new(), signals: Vec::new() } }

    /// Validate structural invariants before serialization or handing a tree to the compositor.
    pub fn validate(&self) -> Result<(), DocumentError> {
        let mut ids = BTreeSet::new();
        let mut stack = vec![&self.root];
        while let Some(node) = stack.pop() {
            if let Some(id) = &node.id {
                if id.trim().is_empty() || !ids.insert(id.as_str()) {
                    return Err(DocumentError::DuplicateOrEmptyId(id.clone()));
                }
            }
            if node.props.len() > u16::MAX as usize {
                return Err(DocumentError::TooManyProperties(node.props.len()));
            }
            for prop in &node.props {
                match &prop.value {
                    PropertyValue::F32(value) if !value.is_finite() =>
                        return Err(DocumentError::NonFiniteProperty(prop.key)),
                    PropertyValue::DimPair(a, b) if !a.is_finite() || !b.is_finite() =>
                        return Err(DocumentError::NonFiniteProperty(prop.key)),
                    PropertyValue::TokenRef(index) if *index as usize >= self.theme.len() =>
                        return Err(DocumentError::InvalidThemeToken(*index)),
                    _ => {}
                }
                if prop.key == PropertyKey::NodeId {
                    return Err(DocumentError::ReservedProperty(prop.key));
                }
                match prop.binding {
                    BindingMode::Signal(index) => {
                        let signal = self.signals.get(index as usize)
                            .ok_or(DocumentError::InvalidSignalIndex(index))?;
                        let compatible = match signal.kind {
                            SignalKind::Bool => !matches!(&prop.value, PropertyValue::DimPair(_, _)),
                            SignalKind::F32 => matches!(&prop.value, PropertyValue::F32(_)),
                            SignalKind::String => matches!(&prop.value, PropertyValue::String(_)),
                        };
                        if !compatible {
                            return Err(DocumentError::InvalidBinding(prop.key));
                        }
                    }
                    BindingMode::Token if !matches!(&prop.value, PropertyValue::TokenRef(_)) =>
                        return Err(DocumentError::InvalidBinding(prop.key)),
                    BindingMode::Literal if matches!(&prop.value, PropertyValue::TokenRef(_)) =>
                        return Err(DocumentError::InvalidBinding(prop.key)),
                    _ => {}
                }
            }
            stack.extend(node.children.iter());
        }
        for token in &self.theme {
            if token.name.trim().is_empty() {
                return Err(DocumentError::InvalidThemeName);
            }
            match &token.value {
                PropertyValue::F32(value) if !value.is_finite() =>
                    return Err(DocumentError::NonFiniteThemeValue),
                PropertyValue::DimPair(a, b) if !a.is_finite() || !b.is_finite() =>
                    return Err(DocumentError::NonFiniteThemeValue),
                PropertyValue::TokenRef(_) =>
                    return Err(DocumentError::NestedThemeToken),
                _ => {}
            }
        }
        let mut theme_names = BTreeSet::new();
        for token in &self.theme {
            if !theme_names.insert((token.namespace.source_name(), token.name.as_str())) {
                return Err(DocumentError::DuplicateThemeName(token.name.clone()));
            }
        }
        for signal in &self.signals {
            if !signal.current_value.is_finite() || signal.params.iter().any(|v| !v.is_finite()) {
                return Err(DocumentError::NonFiniteSignal);
            }
            if (signal.kind == SignalKind::String) != signal.string_value.is_some() ||
                (signal.kind == SignalKind::Bool &&
                    signal.current_value != 0.0 && signal.current_value != 1.0) {
                return Err(DocumentError::InvalidSignalValue);
            }
        }
        Ok(())
    }

    /// Emit the canonical scene-graph source form. No CSS cascade is retained in this output.
    pub fn format_canonical_source(&self) -> String {
        let mut out = String::new();
        if !self.theme.is_empty() {
            let _ = writeln!(out, "theme {{");
            for token in &self.theme {
                let _ = writeln!(out, "  {}.{}: {}", token.namespace.source_name(), token.name, format_value(&token.value));
            }
            let _ = writeln!(out, "}}");
        }
        for (index, signal) in self.signals.iter().enumerate() {
            let kind = match signal.kind { SignalKind::Bool => "bool", SignalKind::F32 => "f32", SignalKind::String => "string" };
            let initial = match signal.kind {
                SignalKind::Bool => if signal.current_value != 0.0 { "true".to_owned() } else { "false".to_owned() },
                SignalKind::F32 => signal.current_value.to_string(),
                SignalKind::String => format!("\"{}\"", escape_string(signal.string_value.as_deref().unwrap_or_default())),
            };
            let _ = writeln!(out, "state signal_{index}: {kind} = {initial}");
        }
        write_node(&self.root, 0, &mut out, &self.signals);
        out
    }
}
fn write_node(node: &SceneNode, depth: usize, out: &mut String, signals: &[Signal]) {
    let indent = "  ".repeat(depth);
    let mut first = true;
    let mut has_conditional = false;
    let _ = write!(out, "{indent}{}(", node.kind.source_name());
    if let Some(id) = &node.id {
        let _ = write!(out, "id: \"{}\"", escape_string(id));
        first = false;
    }
    if node.kind == NodeKind::Image {
        if let Some(source) = &node.payload {
            if !first { let _ = write!(out, ", "); }
            let _ = write!(out, "src: \"{}\"", escape_string(source));
            first = false;
        }
    }
    for prop in &node.props {
        if matches!(prop.key, PropertyKey::Condition | PropertyKey::LegacyAttribute) { continue; }
        match prop.binding {
            BindingMode::Signal(signal) if signals.get(signal as usize)
                .is_some_and(|value| value.kind == SignalKind::Bool) => {
                    has_conditional = true;
                }
            BindingMode::Signal(signal) => {
                if !first { let _ = write!(out, ", "); }
                let _ = write!(out, "{}: $signal_{signal}", prop.key.source_name());
                first = false;
            }
            BindingMode::Literal | BindingMode::Token => {
                if !first { let _ = write!(out, ", "); }
                let _ = write!(out, "{}: {}", prop.key.source_name(), format_value(&prop.value));
                first = false;
            }
        }
    }
    let _ = write!(out, ")");
    let trailing_payload = if node.kind == NodeKind::Image { None }
        else if node.kind == NodeKind::Path { None }
        else { node.payload.as_deref() };
    if let Some(payload) = trailing_payload {
        let _ = write!(out, " \"{}\"", escape_string(payload));
    }
    if node.children.is_empty() && !has_conditional {
        let _ = writeln!(out);
        return;
    }
    for prop in &node.props {
        if prop.key == PropertyKey::Condition { continue; }
        if let BindingMode::Signal(signal) = prop.binding {
            if signals.get(signal as usize).is_some_and(|value| value.kind == SignalKind::Bool) {
                let condition = node.props.iter().find_map(|candidate| {
                    if candidate.key != PropertyKey::Condition { return None; }
                    match (&candidate.value, candidate.binding) {
                        (PropertyValue::String(name), BindingMode::Literal) => {
                            let prefix = format!("{signal}:");
                            name.strip_prefix(&prefix)
                        }
                        _ => None,
                    }
                });
                let _ = write!(out, " @signal($signal_{signal}) {{ {}: {} }}",
                    prop.key.source_name(), format_value(&prop.value));
                if let Some(condition) = condition {
                    let _ = write!(out, " /* condition: {} */", escape_string(condition));
                }
            }
        }
    }
    if node.children.is_empty() {
        let _ = writeln!(out);
        return;
    }
    let _ = writeln!(out, " {{");
    for child in &node.children { write_node(child, depth + 1, out, signals); }
    let _ = writeln!(out, "{indent}}}");
}

fn format_value(value: &PropertyValue) -> String {
    match value {
        PropertyValue::F32(value) => format!("{value}"),
        PropertyValue::Rgba(value) => format!("#{value:08x}"),
        PropertyValue::DimPair(a, b) => format!("[{a}, {b}]"),
        PropertyValue::TokenRef(index) => format!("$token_{index}"),
        PropertyValue::String(value) => format!("\"{}\"", escape_string(value)),
    }
}
pub(crate) fn escape_string(value: &str) -> String {
    value.chars().flat_map(|ch| match ch {
        '\\' => "\\\\".chars().collect::<Vec<_>>(), '"' => "\\\"".chars().collect(),
        '\n' => "\\n".chars().collect(), '\r' => "\\r".chars().collect(),
        '\t' => "\\t".chars().collect(), ch if ch.is_control() => "�".chars().collect(),
        ch => vec![ch],
    }).collect()
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DocumentError {
    DuplicateOrEmptyId(String), TooManyProperties(usize), NonFiniteProperty(PropertyKey),
    InvalidSignalIndex(u32), InvalidSignalValue, NonFiniteSignal,
    InvalidThemeToken(u32), InvalidBinding(PropertyKey),
    InvalidThemeName, DuplicateThemeName(String), NonFiniteThemeValue, NestedThemeToken,
    ReservedProperty(PropertyKey),
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn canonical_writer_keeps_payload_and_node_identity() {
        let mut root = SceneNode::new(NodeKind::Col);
        root.id = Some("root".into());
        root.children.push(SceneNode::new(NodeKind::Text).with_payload("Hello"));
        let source = ResolvedDocument::new(root).format_canonical_source();
        assert!(source.contains("col(id: \"root\")"));
        assert!(source.contains("\"Hello\""));
    }
    #[test]
    fn validation_rejects_duplicate_ids() {
        let mut root = SceneNode::new(NodeKind::Col);
        root.id = Some("same".into());
        let mut child = SceneNode::new(NodeKind::Box);
        child.id = Some("same".into());
        root.children.push(child);
        assert!(matches!(ResolvedDocument::new(root).validate(),
            Err(DocumentError::DuplicateOrEmptyId(_))));
    }
}