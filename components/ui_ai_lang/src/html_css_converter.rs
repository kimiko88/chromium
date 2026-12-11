// Copyright 2026
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#![forbid(unsafe_code)]

//! Lowering from Blink-resolved legacy DOM/style snapshots into UI-AI.
//!
//! This module intentionally does not parse HTML or CSS. Blink must first
//! produce a standards-compliant DOM snapshot, resolve external stylesheets,
//! match selectors and export the winning declaration candidates with their
//! full cascade priority. The Rust side performs one deterministic lowering.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use crate::sgbin_writer::{write_sgbin, SgbinWriteError};
use crate::{
    BindingMode, EasingFunction, NodeKind, Property, PropertyKey, PropertyValue,
    ResolvedDocument, SceneNode, Signal, SignalKind, ThemeNamespace, ThemeToken,
};

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum PseudoState { Hover, Focus, Active, Disabled, Invalid, Checked }
impl PseudoState {
    fn source_name(self) -> &'static str {
        match self {
            Self::Hover => "hover", Self::Focus => "focus", Self::Active => "active",
            Self::Disabled => "disabled", Self::Invalid => "invalid", Self::Checked => "checked",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StyleOrigin { UserAgent, User, Author }

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Specificity {
    pub inline: u16,
    pub id: u16,
    pub class_attr_pseudo: u16,
    pub tag: u16,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CascadePriority {
    pub important: bool,
    pub origin: StyleOrigin,
    pub specificity: Specificity,
    /// False for unlayered declarations; true for declarations inside @layer.
    pub layered: bool,
    pub layer_order: i32,
    pub source_order: u64,
}
impl CascadePriority {
    fn key(self) -> (bool, u8, i64, u16, u16, u16, u16, u64) {
        // CSS cascade order compares origin/importance, then cascade layer,
        // then specificity and source order. Unlayered normal declarations
        // outrank layered normal declarations; important layer order reverses.
        let origin_order = match (self.important, self.origin) {
            (false, StyleOrigin::UserAgent) => 0,
            (false, StyleOrigin::User) => 1,
            (false, StyleOrigin::Author) => 2,
            (true, StyleOrigin::Author) => 0,
            (true, StyleOrigin::User) => 1,
            (true, StyleOrigin::UserAgent) => 2,
        };
        let layer_order = match (self.important, self.layered) {
            (false, false) => i64::MAX,
            (false, true) => i64::from(self.layer_order),
            (true, false) => i64::MIN,
            (true, true) => -i64::from(self.layer_order),
        };
        (
            self.important,
            origin_order,
            layer_order,
            self.specificity.inline,
            self.specificity.id,
            self.specificity.class_attr_pseudo,
            self.specificity.tag,
            self.source_order,
        )
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct MatchedDeclaration {
    pub property: String,
    pub value: String,
    pub selector: String,
    pub priority: CascadePriority,
    pub pseudo_state: Option<PseudoState>,
    /// For simple class state selectors such as .drawer.open, Blink exports
    /// the class token that toggles the matched rule (here: "open").
    pub state_class: Option<String>,
    /// Stable Blink stylesheet identity. Inline declarations use None.
    pub stylesheet_id: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct IntrinsicSize { pub width: f32, pub height: f32 }

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PositionContext {
    /// Fixed coordinates are relative to the document viewport.
    Viewport,
    /// Absolute coordinates are relative to this node's nearest positioned ancestor.
    ContainingBlock,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LegacyNodeType { Element, Text }

#[derive(Clone, Debug, PartialEq)]
pub struct LegacyNode {
    pub node_type: LegacyNodeType,
    pub tag: String,
    pub id: Option<String>,
    pub classes: Vec<String>,
    pub attributes: BTreeMap<String, String>,
    pub text: Option<String>,
    pub declarations: Vec<MatchedDeclaration>,
    pub children: Vec<LegacyNode>,
    pub intrinsic_size: Option<IntrinsicSize>,
    pub is_shadow_root: bool,
    /// Current runtime pseudo states exported by Blink (for the initial snapshot).
    pub current_pseudo_states: BTreeSet<PseudoState>,
    /// Exported by Blink only when the containing block / viewport is known.
    pub position_context: Option<PositionContext>,
}
impl LegacyNode {
    pub fn element(tag: impl Into<String>) -> Self {
        Self {
            node_type: LegacyNodeType::Element, tag: tag.into(), id: None, classes: Vec::new(),
            attributes: BTreeMap::new(), text: None, declarations: Vec::new(),
            children: Vec::new(), intrinsic_size: None, is_shadow_root: false,
            current_pseudo_states: BTreeSet::new(), position_context: None,
        }
    }
    pub fn text(value: impl Into<String>) -> Self {
        let mut node = Self::element("#text");
        node.node_type = LegacyNodeType::Text;
        node.text = Some(value.into());
        node
    }
    pub fn attr(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.attributes.insert(name.into(), value.into()); self
    }
    pub fn declaration(mut self, declaration: MatchedDeclaration) -> Self {
        self.declarations.push(declaration); self
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UnsupportedConstruct {
    pub selector: String,
    pub construct: String,
    pub detail: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct StylesheetIndex {
    pub required_external: BTreeSet<u64>,
    pub loaded_external: BTreeSet<u64>,
    pub unsupported: Vec<UnsupportedConstruct>,
}
impl StylesheetIndex {
    fn missing_external(&self) -> Vec<u64> {
        self.required_external.difference(&self.loaded_external).copied().collect()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct BlinkPageSnapshot {
    pub root: LegacyNode,
    pub stylesheet_index: StylesheetIndex,
}

#[derive(Clone, Debug, PartialEq)]
pub struct BlinkFragmentSnapshot {
    /// This is a fragment already parsed and styled by Blink, not raw HTML text.
    pub root: LegacyNode,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct InheritedContext {
    pub theme: Vec<ThemeToken>,
    pub signals: Vec<Signal>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum IssueSeverity { Info, Approx, ForceDeopt }

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ConversionIssue {
    pub selector: String,
    pub severity: IssueSeverity,
    pub reason: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ConversionReport { pub issues: Vec<ConversionIssue> }
impl ConversionReport {
    pub fn force_deopt_count(&self) -> usize {
        self.issues.iter().filter(|issue| issue.severity == IssueSeverity::ForceDeopt).count()
    }
    pub fn approximate_count(&self) -> usize {
        self.issues.iter().filter(|issue| issue.severity == IssueSeverity::Approx).count()
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ClassStateBinding {
    pub class_name: String,
    pub signal_index: u32,
    pub legacy_node_id: Option<String>,
}
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ClassStateMap { pub bindings: Vec<ClassStateBinding> }

#[derive(Clone, Debug, PartialEq)]
pub struct ConvertedPage {
    pub resolved: ResolvedDocument,
    pub sgbin: Vec<u8>,
    pub source_text: String,
    pub legacy_id_map: BTreeMap<String, u32>,
    pub class_state_map: ClassStateMap,
    /// Stable converter-generated state identifiers mapped to SignalTable indices.
    pub signal_names: BTreeMap<String, u32>,
    pub report: ConversionReport,
    pub deopt_score: u32,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ConverterError {
    RecursionLimit,
    InvalidResolvedDocument(String),
    SgbinWrite(String),
    InvalidLength(String),
}
impl From<SgbinWriteError> for ConverterError {
    fn from(value: SgbinWriteError) -> Self { Self::SgbinWrite(format!("{value:?}")) }
}

#[derive(Clone, Default)]
struct ResolvedStyle {
    normal: BTreeMap<String, MatchedDeclaration>,
    pseudo: BTreeMap<PseudoState, BTreeMap<String, MatchedDeclaration>>,
    class_state: BTreeMap<String, BTreeMap<String, MatchedDeclaration>>,
}

fn winner_map(declarations: impl Iterator<Item = MatchedDeclaration>) -> BTreeMap<String, MatchedDeclaration> {
    let mut winners: BTreeMap<String, MatchedDeclaration> = BTreeMap::new();
    for declaration in declarations {
        let replace = winners.get(&declaration.property)
            .map(|current| declaration.priority.key() > current.priority.key())
            .unwrap_or(true);
        if replace { winners.insert(declaration.property.clone(), declaration); }
    }
    winners
}

fn resolve_style(
    node: &LegacyNode,
    stylesheet_index: &StylesheetIndex,
    report: &mut ConversionReport,
) -> ResolvedStyle {
    let mut normal = Vec::new();
    let mut pseudo: HashMap<PseudoState, Vec<MatchedDeclaration>> = HashMap::new();
    let mut classes: HashMap<String, Vec<MatchedDeclaration>> = HashMap::new();

    for declaration in &node.declarations {
        if let Some(sheet_id) = declaration.stylesheet_id {
            if stylesheet_index.required_external.contains(&sheet_id) &&
                !stylesheet_index.loaded_external.contains(&sheet_id) {
                report.issues.push(ConversionIssue {
                    selector: declaration.selector.clone(),
                    severity: IssueSeverity::ForceDeopt,
                    reason: format!("external stylesheet {sheet_id} is required but absent from the Blink snapshot"),
                });
                continue;
            }
        }
        if declaration.selector.contains(":has(") {
            report.issues.push(ConversionIssue {
                selector: declaration.selector.clone(),
                severity: IssueSeverity::ForceDeopt,
                reason: "the selector uses :has(); its relational matching semantics must remain in Blink".into(),
            });
        }
        if let Some(state) = declaration.pseudo_state {
            pseudo.entry(state).or_default().push(declaration.clone());
        } else if let Some(class_name) = &declaration.state_class {
            classes.entry(class_name.clone()).or_default().push(declaration.clone());
        } else {
            normal.push(declaration.clone());
        }
    }

    let mut resolved_normal = winner_map(normal.into_iter());
    // Blink exports matched declarations after stylesheet loading. Expand only
    // simple shorthand values here; complex values stay on the Blink path.
    for shorthand in ["margin", "padding"] {
        if let Some(declaration) = resolved_normal.get(shorthand).cloned() {
            let tokens: Vec<&str> = declaration.value.split_whitespace().collect();
            let expanded = match tokens.as_slice() {
                [all] => Some([*all, *all, *all, *all]),
                [vertical, horizontal] => Some([*vertical, *horizontal, *vertical, *horizontal]),
                [top, horizontal, bottom] => Some([*top, *horizontal, *bottom, *horizontal]),
                [top, right, bottom, left] => Some([*top, *right, *bottom, *left]),
                _ => None,
            };
            if let Some(values) = expanded {
                let names = match shorthand {
                    "margin" => ["margin-top", "margin-right", "margin-bottom", "margin-left"],
                    _ => ["padding-top", "padding-right", "padding-bottom", "padding-left"],
                };
                for (name, value) in names.into_iter().zip(values) {
                    let mut longhand = declaration.clone();
                    longhand.property = name.to_owned();
                    longhand.value = value.to_owned();
                    let replace = resolved_normal.get(name)
                        .map(|current| longhand.priority.key() > current.priority.key())
                        .unwrap_or(true);
                    if replace { resolved_normal.insert(name.to_owned(), longhand); }
                }
            } else {
                report.issues.push(ConversionIssue {
                    selector: declaration.selector.clone(),
                    severity: IssueSeverity::ForceDeopt,
                    reason: format!("{shorthand} shorthand contains a complex value that cannot be safely expanded"),
                });
            }
        }
    }

    ResolvedStyle {
        normal: resolved_normal,
        pseudo: pseudo.into_iter().map(|(state, declarations)| (state, winner_map(declarations.into_iter()))).collect(),
        class_state: classes.into_iter().map(|(name, declarations)| (name, winner_map(declarations.into_iter()))).collect(),
    }
}

struct ConversionContext<'a> {
    stylesheet_index: &'a StylesheetIndex,
    report: ConversionReport,
    signals: Vec<Signal>,
    state_signals: HashMap<String, u32>,
    class_state_map: ClassStateMap,
    theme: Vec<ThemeToken>,
}

impl<'a> ConversionContext<'a> {
    fn new(index: &'a StylesheetIndex, inherited: &InheritedContext) -> Self {
        Self {
            stylesheet_index: index,
            report: ConversionReport::default(),
            signals: inherited.signals.clone(),
            state_signals: HashMap::new(),
            class_state_map: ClassStateMap::default(),
            theme: inherited.theme.clone(),
        }
    }

    fn state_signal(&mut self, key: String, current: bool) -> u32 {
        if let Some(index) = self.state_signals.get(&key) { return *index; }
        let index = self.signals.len() as u32;
        self.signals.push(Signal {
            kind: SignalKind::Bool, easing: EasingFunction::Linear, source_signal: index,
            params: [0.0, 0.0, 0.0], current_value: if current { 1.0 } else { 0.0 },
            string_value: None,
        });
        self.state_signals.insert(key, index);
        index
    }

    fn issue(&mut self, selector: &str, severity: IssueSeverity, reason: impl Into<String>) {
        self.report.issues.push(ConversionIssue {
            selector: selector.to_owned(), severity, reason: reason.into(),
        });
    }
}

fn selector_for(node: &LegacyNode) -> String {
    if let Some(id) = &node.id { return format!("#{}", id); }
    if !node.classes.is_empty() { return format!(".{}", node.classes.join(".")); }
    node.tag.clone()
}

fn parse_length(value: &str) -> Option<f32> {
    let value = value.trim();
    if value == "0" { return Some(0.0); }
    let numeric = value.strip_suffix("px").or_else(|| value.strip_suffix("dip"))
        .or_else(|| value.strip_suffix("pt"))?;
    let parsed = numeric.trim().parse::<f32>().ok()?;
    if parsed.is_finite() { Some(parsed) } else { None }
}

fn parse_number(value: &str) -> Option<f32> {
    let parsed = value.trim().parse::<f32>().ok()?;
    if parsed.is_finite() { Some(parsed) } else { None }
}

fn parse_color(value: &str) -> Option<u32> {
    let value = value.trim().to_ascii_lowercase();
    if let Some(hex) = value.strip_prefix('#') {
        return match hex.len() {
            3 => {
                let r = u32::from_str_radix(&hex[0..1], 16).ok()? * 17;
                let g = u32::from_str_radix(&hex[1..2], 16).ok()? * 17;
                let b = u32::from_str_radix(&hex[2..3], 16).ok()? * 17;
                Some((r << 24) | (g << 16) | (b << 8) | 0xff)
            }
            6 => Some((u32::from_str_radix(hex, 16).ok()? << 8) | 0xff),
            8 => u32::from_str_radix(hex, 16).ok(),
            _ => None,
        };
    }
    if let Some(inner) = value.strip_prefix("rgb(").and_then(|v| v.strip_suffix(')')) {
        let channels: Vec<u32> = inner.split(',').map(|part| part.trim().parse::<u32>().ok()).collect::<Option<Vec<_>>>()?;
        if channels.len() == 3 && channels.iter().all(|v| *v <= 255) {
            return Some((channels[0] << 24) | (channels[1] << 16) | (channels[2] << 8) | 0xff);
        }
    }
    match value.as_str() {
        "black" => Some(0x000000ff), "white" => Some(0xffffffff), "red" => Some(0xff0000ff),
        "green" => Some(0x008000ff), "blue" => Some(0x0000ffff), "transparent" => Some(0x00000000),
        _ => None,
    }
}

fn css_property(name: &str, value: &str) -> Option<(PropertyKey, PropertyValue)> {
    let value = value.trim();
    let number = || parse_length(value).or_else(|| parse_number(value));
    Some(match name {
        "width" => (PropertyKey::Width, PropertyValue::F32(number()?)),
        "height" => (PropertyKey::Height, PropertyValue::F32(number()?)),
        "min-width" => (PropertyKey::MinWidth, PropertyValue::F32(number()?)),
        "max-width" => (PropertyKey::MaxWidth, PropertyValue::F32(number()?)),
        "min-height" => (PropertyKey::MinHeight, PropertyValue::F32(number()?)),
        "max-height" => (PropertyKey::MaxHeight, PropertyValue::F32(number()?)),
        "flex-grow" => (PropertyKey::Grow, PropertyValue::F32(parse_number(value)?)),
        "flex-shrink" => (PropertyKey::Shrink, PropertyValue::F32(parse_number(value)?)),
        "justify-content" => (PropertyKey::Pack, PropertyValue::String(match value {
            "flex-start" | "start" => "start", "flex-end" | "end" => "end",
            "center" => "center", "space-between" => "between",
            "space-around" => "around", "space-evenly" => "evenly", _ => return None,
        }.into())),
        "align-items" | "align-self" => (PropertyKey::Align, PropertyValue::String(match value {
            "flex-start" | "start" => "start", "flex-end" | "end" => "end",
            "center" => "center", "baseline" => "baseline", "stretch" => "stretch", _ => return None,
        }.into())),
        "gap" => (PropertyKey::Gap, PropertyValue::F32(number()?)),
        "column-gap" => (PropertyKey::ColumnGap, PropertyValue::F32(number()?)),
        "row-gap" => (PropertyKey::RowGap, PropertyValue::F32(number()?)),
        "background-color" | "color" => {
            let key = if name == "color" { PropertyKey::Color } else { PropertyKey::Background };
            (key, PropertyValue::Rgba(parse_color(value)?))
        }
        "border-radius" => (PropertyKey::Radius, PropertyValue::F32(number()?)),
        "object-fit" => (PropertyKey::Fit, PropertyValue::String(value.to_owned())),
        "opacity" => {
            let parsed = parse_number(value)?;
            if !(0.0..=1.0).contains(&parsed) { return None; }
            (PropertyKey::Opacity, PropertyValue::F32(parsed))
        }
        "z-index" => (PropertyKey::Z, PropertyValue::F32(parse_number(value)?)),
        "font-size" => (PropertyKey::FontSize, PropertyValue::F32(number()?)),
        "font-weight" => (PropertyKey::FontWeight, PropertyValue::String(value.to_owned())),
        "text-align" => (PropertyKey::TextAlign, PropertyValue::String(value.to_owned())),
        "line-clamp" => (PropertyKey::Lines, PropertyValue::F32(parse_number(value)?)),
        "border" => (PropertyKey::Border, PropertyValue::String(value.to_owned())),
        "box-shadow" => (PropertyKey::Shadow, PropertyValue::String(value.to_owned())),
        "grid-template-columns" => (PropertyKey::GridColumns, PropertyValue::String(value.to_owned())),
        "grid-template-rows" => (PropertyKey::GridRows, PropertyValue::String(value.to_owned())),
        "object-fit" => (PropertyKey::Fit, PropertyValue::String(value.to_owned())),
        "fill" => (PropertyKey::Background, PropertyValue::Rgba(parse_color(value)?)),
        "stroke" => (PropertyKey::Color, PropertyValue::Rgba(parse_color(value)?)),
        "padding" => {
            let values: Vec<&str> = value.split_whitespace().collect();
            let lengths: Option<Vec<f32>> = values.iter().map(|part| parse_length(part)).collect();
            let lengths = lengths?;
            let edges = match lengths.as_slice() {
                [all] => [*all, *all, *all, *all],
                [vertical, horizontal] => [*vertical, *horizontal, *vertical, *horizontal],
                [top, horizontal, bottom] => [*top, *horizontal, *bottom, *horizontal],
                [top, right, bottom, left] => [*top, *right, *bottom, *left],
                _ => return None,
            };
            if edges[0] == edges[2] && edges[1] == edges[3] {
                (PropertyKey::Pad, PropertyValue::DimPair(edges[0], edges[1]))
            } else {
                (PropertyKey::Pad, PropertyValue::String(format!("{}px {}px {}px {}px", edges[0], edges[1], edges[2], edges[3])))
            }
        }
        _ => return None,
    })
}

fn append_property(node: &mut SceneNode, key: PropertyKey, value: PropertyValue, binding: BindingMode) {
    node.props.push(Property { key, value, binding });
}

fn read_length(style: &ResolvedStyle, name: &str) -> Option<f32> {
    style.normal.get(name).and_then(|declaration| parse_length(&declaration.value))
}

fn sibling_margin(children: &[LegacyNode], index: &StylesheetIndex, property: &str) -> Option<f32> {
    if children.len() < 2 { return None; }
    let mut common = None;
    for child in children {
        let mut ignored = ConversionReport::default();
        let style = resolve_style(child, index, &mut ignored);
        let value = style.normal.get(property).map(|d| d.value.as_str())?;
        let amount = parse_length(value)?;
        if amount <= 0.0 { return None; }
        match common {
            None => common = Some(amount),
            Some(current) if (current - amount).abs() < 0.001 => {}
            Some(_) => return None,
        }
    }
    common
}

fn horizontal_auto_mode(node: &LegacyNode, index: &StylesheetIndex) -> Option<&'static str> {
    let mut report = ConversionReport::default();
    let style = resolve_style(node, index, &mut report);
    let left = style.normal.get("margin-left").map(|d| d.value.trim()) == Some("auto");
    let right = style.normal.get("margin-right").map(|d| d.value.trim()) == Some("auto");
    match (left, right) {
        (true, true) => Some("center"),
        (true, false) => Some("end"),
        (false, true) => Some("start"),
        (false, false) => None,
    }
}

fn has_main_axis_basis(node: &LegacyNode, index: &StylesheetIndex, row: bool) -> bool {
    if node.node_type == LegacyNodeType::Text {
        return node.intrinsic_size.is_some();
    }
    let mut report = ConversionReport::default();
    let style = resolve_style(node, index, &mut report);
    let dimension = if row { "width" } else { "height" };
    style.normal.get(dimension).and_then(|declaration| parse_length(&declaration.value)).is_some()
        || node.intrinsic_size.as_ref().is_some_and(|size|
            if row { size.width.is_finite() } else { size.height.is_finite() })
}

fn is_supported_equal_grid_tracks(value: &str) -> bool {
    let value = value.trim();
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


fn node_kind(node: &LegacyNode, style: &ResolvedStyle, ctx: &mut ConversionContext<'_>) -> NodeKind {
    let display = style.normal.get("display").map(|d| d.value.as_str()).unwrap_or("block");
    match node.tag.to_ascii_lowercase().as_str() {
        "form" => NodeKind::Form,
        "input" | "textarea" | "select" => NodeKind::Input,
        "button" => NodeKind::Button,
        "img" => NodeKind::Image,
        "svg" => NodeKind::Vector,
        "path" => NodeKind::Path,
        "a" => NodeKind::Link,
        "strong" | "b" | "em" | "i" | "span" => NodeKind::Run,
        _ => match display {
            "flex" => {
                if style.normal.get("flex-direction").map(|d| d.value.as_str()).unwrap_or("row") == "column" {
                    NodeKind::Col
                } else { NodeKind::Row }
            }
            "grid" => NodeKind::Grid,
            "none" => {
                ctx.issue(&selector_for(node), IssueSeverity::ForceDeopt, "display:none requires Blink visibility / lifecycle semantics");
                NodeKind::Box
            }
            "inline" | "inline-block" | "contents" => {
                ctx.issue(&selector_for(node), IssueSeverity::ForceDeopt,
                    format!("display:{display} depends on inline formatting and line breaking not represented by this snapshot"));
                NodeKind::Rich
            }
            "list-item" => {
                ctx.issue(&selector_for(node), IssueSeverity::ForceDeopt,
                    "list-item marker generation must remain in Blink");
                NodeKind::Col
            }
            "block" | "flow-root" => NodeKind::Col,
            _ => {
                ctx.issue(&selector_for(node), IssueSeverity::Approx, format!("display:{display} is lowered to a block container"));
                NodeKind::Col
            }
        }
    }
}

fn add_box_padding(node: &mut SceneNode, style: &ResolvedStyle, ctx: &mut ConversionContext<'_>) {
    let names = ["padding-top", "padding-right", "padding-bottom", "padding-left"];
    if !names.iter().any(|name| style.normal.contains_key(*name)) { return; }
    let mut edges = [0.0f32; 4];
    for (index, name) in names.iter().enumerate() {
        if let Some(declaration) = style.normal.get(*name) {
            if let Some(value) = parse_length(&declaration.value) {
                edges[index] = value;
            } else {
                ctx.issue(&declaration.selector, IssueSeverity::ForceDeopt,
                    format!("{name}: {} is not a finite absolute length", declaration.value));
                return;
            }
        }
    }
    let value = if edges[0] == edges[2] && edges[1] == edges[3] {
        PropertyValue::DimPair(edges[0], edges[1])
    } else {
        PropertyValue::String(format!("{}px {}px {}px {}px", edges[0], edges[1], edges[2], edges[3]))
    };
    append_property(node, PropertyKey::Pad, value, BindingMode::Literal);
}

fn add_normal_style(node: &mut SceneNode, style: &ResolvedStyle, ctx: &mut ConversionContext<'_>) {
    for declaration in style.normal.values() {
        let name = declaration.property.as_str();
        if matches!(name, "display" | "position" | "transform" | "overflow" | "backdrop-filter" |
            "float" | "table-layout" | "margin" | "margin-top" | "margin-right" |
            "margin-bottom" | "margin-left" | "flex-direction" | "content" |
            "padding" | "padding-top" | "padding-right" | "padding-bottom" | "padding-left" |
            "opacity" | "z-index") {
            continue;
        }
        if let Some((key, value)) = css_property(name, &declaration.value) {
            append_property(node, key, value, BindingMode::Literal);
        } else {
            ctx.issue(&declaration.selector, IssueSeverity::Approx,
                format!("CSS declaration {name}: {} is not represented by the UI-AI property set", declaration.value));
        }
    }
    add_box_padding(node, style, ctx);
}

fn pseudo_current(node: &LegacyNode, state: PseudoState) -> bool {
    if node.current_pseudo_states.contains(&state) { return true; }
    match state {
        PseudoState::Disabled => node.attributes.contains_key("disabled"),
        PseudoState::Checked => node.attributes.contains_key("checked"),
        PseudoState::Invalid => node.attributes.get("aria-invalid").map(String::as_str) == Some("true"),
        PseudoState::Focus => node.attributes.get("data-focused").map(String::as_str) == Some("true"),
        PseudoState::Active => node.attributes.get("data-active").map(String::as_str) == Some("true"),
        PseudoState::Hover => false,
    }
}

fn apply_state_styles(
    scene_node: &mut SceneNode,
    node: &LegacyNode,
    style: &ResolvedStyle,
    ctx: &mut ConversionContext<'_>,
) {
    // IDs and names are stable across re-conversion. For anonymous elements,
    // the current signal count provides a deterministic per-node discriminator
    // because convert_node visits the legacy tree in preorder.
    let identity = node.id.clone().unwrap_or_else(|| {
        format!(
            "{}:{}:{}",
            node.tag,
            node.attributes.get("name").map(String::as_str).unwrap_or(""),
            ctx.state_signals.len()
        )
    });

    for (state, declarations) in &style.pseudo {
        let key = format!("pseudo:{}:{identity}", state.source_name());
        let signal = ctx.state_signal(key, pseudo_current(node, *state));
        scene_node.props.push(Property {
            key: PropertyKey::Condition,
            value: PropertyValue::String(format!("{signal}:{}", state.source_name())),
            binding: BindingMode::Literal,
        });
        for declaration in declarations.values() {
            if let Some((property, value)) = css_property(&declaration.property, &declaration.value) {
                append_property(scene_node, property, value, BindingMode::Signal(signal));
            } else {
                ctx.issue(&declaration.selector, IssueSeverity::Approx,
                    format!("conditional declaration {} could not be lowered", declaration.property));
            }
        }
    }

    // Accessibility and Autofill need these current states even if no CSS
    // selector references them. They remain SignalTable entries; this does not
    // synthesize DOM nodes or add visual styling.
    for state in [
        PseudoState::Disabled,
        PseudoState::Focus,
        PseudoState::Checked,
        PseudoState::Invalid,
    ] {
        if style.pseudo.contains_key(&state) {
            continue;
        }
        let key = format!("pseudo:{}:{identity}", state.source_name());
        let signal = ctx.state_signal(key, pseudo_current(node, state));
        scene_node.props.push(Property {
            key: PropertyKey::Condition,
            value: PropertyValue::String(format!("{signal}:{}", state.source_name())),
            binding: BindingMode::Literal,
        });
    }

    for (class_name, declarations) in &style.class_state {
        let signal_key = format!("class:{}:{identity}", class_name);
        let signal = ctx.state_signal(signal_key, node.classes.iter().any(|value| value == class_name));
        ctx.class_state_map.bindings.push(ClassStateBinding {
            class_name: class_name.clone(),
            signal_index: signal,
            legacy_node_id: node.id.clone(),
        });
        scene_node.props.push(Property {
            key: PropertyKey::Condition,
            value: PropertyValue::String(format!("{signal}:class:{class_name}")),
            binding: BindingMode::Literal,
        });
        for declaration in declarations.values() {
            if let Some((property, value)) = css_property(&declaration.property, &declaration.value) {
                append_property(scene_node, property, value, BindingMode::Signal(signal));
            } else {
                ctx.issue(&declaration.selector, IssueSeverity::Approx,
                    format!("class-state declaration {} could not be lowered", declaration.property));
            }
        }
    }
}

fn margin_wrapper(node: SceneNode, style: &ResolvedStyle, suppress_right: bool, suppress_bottom: bool,
                  suppress_auto: bool, ctx: &mut ConversionContext<'_>, selector: &str) -> SceneNode {
    let auto_left = style.normal.get("margin-left").map(|d| d.value.trim()) == Some("auto");
    let auto_right = style.normal.get("margin-right").map(|d| d.value.trim()) == Some("auto");
    let names = ["margin-top", "margin-right", "margin-bottom", "margin-left"];
    for name in names {
        if let Some(declaration) = style.normal.get(name) {
            let is_supported_auto = suppress_auto &&
                ((name == "margin-left" && auto_left) || (name == "margin-right" && auto_right));
            if parse_length(&declaration.value).is_none() && !is_supported_auto {
                ctx.issue(selector, IssueSeverity::ForceDeopt,
                    format!("{name}: {} cannot be represented by border-box spacing", declaration.value));
                return node;
            }
        }
    }
    if (auto_left || auto_right) && !suppress_auto {
        ctx.issue(selector, IssueSeverity::ForceDeopt,
            "auto horizontal margins were not attached to a convertible layout parent");
        return node;
    }
    let top = read_length(style, "margin-top").unwrap_or(0.0);
    let mut right = read_length(style, "margin-right").unwrap_or(0.0);
    let bottom = if suppress_bottom { 0.0 } else { read_length(style, "margin-bottom").unwrap_or(0.0) };
    let mut left = read_length(style, "margin-left").unwrap_or(0.0);
    if [top, right, bottom, left].iter().any(|value| *value < 0.0) {
        ctx.issue(selector, IssueSeverity::ForceDeopt,
            "negative CSS margins cannot be lowered to non-negative padding without changing geometry");
        return node;
    }
    if suppress_right { right = 0.0; }
    if suppress_auto { left = 0.0; right = 0.0; }

    if top == 0.0 && right == 0.0 && bottom == 0.0 && left == 0.0 { return node; }
    let mut wrapper = SceneNode::new(NodeKind::Box);
    append_property(&mut wrapper, PropertyKey::Pad,
        PropertyValue::String(format!("{top}px {right}px {bottom}px {left}px")), BindingMode::Literal);
    wrapper.children.push(node);
    ctx.issue(selector, IssueSeverity::Approx,
        "non-collapsible or non-uniform CSS margins are preserved as an explicit padding wrapper");
    wrapper
}

fn parse_transform(value: &str) -> Option<Vec<Property>> {
    let mut props = Vec::new();
    let mut rest = value.trim();
    while !rest.is_empty() && rest != "none" {
        let open = rest.find('(')?;
        let close = rest[open + 1..].find(')')? + open + 1;
        let function = rest[..open].trim();
        let args: Vec<&str> = rest[open + 1..close].split(',').map(str::trim).collect();
        match function {
            "translate" => {
                props.push(Property::literal(PropertyKey::TranslateX, PropertyValue::F32(parse_length(args.first().copied()?)?)));
                if let Some(y) = args.get(1) { props.push(Property::literal(PropertyKey::TranslateY, PropertyValue::F32(parse_length(y)?))); }
            }
            "translateX" => props.push(Property::literal(PropertyKey::TranslateX, PropertyValue::F32(parse_length(args.first().copied()?)?))),
            "translateY" => props.push(Property::literal(PropertyKey::TranslateY, PropertyValue::F32(parse_length(args.first().copied()?)?))),
            "rotate" => {
                let value = args.first()?.strip_suffix("deg")?.trim().parse::<f32>().ok()?;
                props.push(Property::literal(PropertyKey::Rotate, PropertyValue::F32(value)));
            }
            "scale" => props.push(Property::literal(PropertyKey::Scale, PropertyValue::F32(parse_number(args.first().copied()?)?))),
            _ => return None,
        }
        rest = rest[close + 1..].trim_start();
    }
    Some(props)
}

fn legacy_position_context_is_valid(position: &str, context: Option<PositionContext>) -> bool {
    matches!(
        (position, context),
        ("fixed", Some(PositionContext::Viewport)) |
        ("absolute", Some(PositionContext::ContainingBlock))
    )
}

fn gpu_wrappers(
    mut node: SceneNode,
    style: &ResolvedStyle,
    ctx: &mut ConversionContext<'_>,
    selector: &str,
    position_context: Option<PositionContext>,
) -> SceneNode {
    if let Some(transform) = style.normal.get("transform") {
        if transform.value != "none" {
            match parse_transform(&transform.value) {
                Some(props) => {
                    let mut wrapper = SceneNode::new(NodeKind::Transform);
                    wrapper.props = props;
                    wrapper.children.push(node);
                    node = wrapper;
                }
                None => ctx.issue(selector, IssueSeverity::ForceDeopt,
                    format!("transform value '{}' is outside the supported affine subset", transform.value)),
            }
        }
    }

    let opacity = style.normal.get("opacity").and_then(|d| parse_number(&d.value)).unwrap_or(1.0);
    let z = style.normal.get("z-index").and_then(|d| parse_number(&d.value));
    if opacity < 1.0 || z.is_some() {
        let mut wrapper = SceneNode::new(NodeKind::Layer);
        if opacity < 1.0 { append_property(&mut wrapper, PropertyKey::Opacity, PropertyValue::F32(opacity), BindingMode::Literal); }
        if let Some(z) = z { append_property(&mut wrapper, PropertyKey::Z, PropertyValue::F32(z), BindingMode::Literal); }
        wrapper.children.push(node);
        node = wrapper;
    }

    if style.normal.get("overflow").map(|d| d.value.as_str()) == Some("hidden") ||
        style.normal.get("overflow-x").map(|d| d.value.as_str()) == Some("hidden") ||
        style.normal.get("overflow-y").map(|d| d.value.as_str()) == Some("hidden") {
        let mut wrapper = SceneNode::new(NodeKind::Clip);
        append_property(&mut wrapper, PropertyKey::Clip, PropertyValue::String("rect".into()), BindingMode::Literal);
        if let Some(radius) = style.normal.get("border-radius").and_then(|d| parse_length(&d.value)) {
            append_property(&mut wrapper, PropertyKey::Radius, PropertyValue::F32(radius), BindingMode::Literal);
        }
        wrapper.children.push(node);
        node = wrapper;
    }

    if let Some(filter) = style.normal.get("backdrop-filter") {
        if let Some(inner) = filter.value.strip_prefix("blur(").and_then(|value| value.strip_suffix(')')) {
            if let Some(radius) = parse_length(inner) {
                let mut wrapper = SceneNode::new(NodeKind::Effect);
                append_property(&mut wrapper, PropertyKey::BackdropBlur, PropertyValue::F32(radius), BindingMode::Literal);
                wrapper.children.push(node);
                node = wrapper;
            } else {
                ctx.issue(selector, IssueSeverity::ForceDeopt, "backdrop-filter blur radius could not be normalized");
            }
        } else if filter.value != "none" {
            ctx.issue(selector, IssueSeverity::ForceDeopt, "only backdrop-filter: blur(length) is represented");
        }
    }

    if let Some(position) = style.normal.get("position").map(|d| d.value.as_str()) {
        if matches!(position, "fixed" | "absolute" | "sticky") {
            let context_known = legacy_position_context_is_valid(position, position_context);
            let reason = match (position, context_known) {
                ("fixed", true) => "fixed positioning still needs root-viewport hoisting in the Blink/scene-graph bridge",
                ("absolute", true) => "absolute positioning still needs relocation to the exact containing-block node",
                ("sticky", _) => "sticky positioning depends on scroll-container constraints and scroll-time updates",
                _ => "Blink did not export the viewport / containing-block context",
            };
            ctx.issue(selector, IssueSeverity::ForceDeopt, reason);
        }
    }
    node
}

fn add_element_attributes(node: &mut SceneNode, legacy: &LegacyNode, ctx: &mut ConversionContext<'_>) {
    match legacy.tag.to_ascii_lowercase().as_str() {
        "form" => {
            if let Some(action) = legacy.attributes.get("action") {
                append_property(node, PropertyKey::Action, PropertyValue::String(action.clone()), BindingMode::Literal);
            } else {
                ctx.issue(&selector_for(legacy), IssueSeverity::ForceDeopt,
                    "form action is absent; the HTML default submits to the current document URL");
            }
            let method = legacy.attributes.get("method").map(|value| value.to_ascii_lowercase())
                .unwrap_or_else(|| "get".into());
            if method == "get" || method == "post" {
                append_property(node, PropertyKey::FormMethod, PropertyValue::String(method), BindingMode::Literal);
            } else {
                ctx.issue(&selector_for(legacy), IssueSeverity::ForceDeopt,
                    "UI-AI form supports only GET and POST submission methods");
            }
        }
        "input" | "textarea" | "select" => {
            if let Some(name) = legacy.attributes.get("name") {
                append_property(node, PropertyKey::Name, PropertyValue::String(name.clone()), BindingMode::Literal);
            }
            let kind = legacy.attributes.get("type").map(|value| value.to_ascii_lowercase())
                .unwrap_or_else(|| "text".into());
            if ["text", "email", "password", "number", "checkbox"].contains(&kind.as_str()) {
                append_property(node, PropertyKey::InputKind, PropertyValue::String(kind), BindingMode::Literal);
            } else {
                ctx.issue(&selector_for(legacy), IssueSeverity::ForceDeopt,
                    format!("input type '{kind}' is not supported by the UI-AI input primitive"));
            }
            if legacy.tag.eq_ignore_ascii_case("select") {
                ctx.issue(&selector_for(legacy), IssueSeverity::ForceDeopt,
                    "select options, selected value and keyboard semantics must remain in Blink");
            }
            if let Some(placeholder) = legacy.attributes.get("placeholder") {
                append_property(node, PropertyKey::Placeholder, PropertyValue::String(placeholder.clone()), BindingMode::Literal);
            }
            append_property(node, PropertyKey::Required,
                PropertyValue::F32(if legacy.attributes.contains_key("required") { 1.0 } else { 0.0 }), BindingMode::Literal);
            append_property(node, PropertyKey::Disabled,
                PropertyValue::F32(if legacy.attributes.contains_key("disabled") { 1.0 } else { 0.0 }), BindingMode::Literal);
        }
        "img" => {
            if let Some(alt) = legacy.attributes.get("alt") {
                append_property(node, PropertyKey::Alt, PropertyValue::String(alt.clone()), BindingMode::Literal);
            } else {
                ctx.issue(&selector_for(legacy), IssueSeverity::ForceDeopt,
                    "UI-AI img requires alt text; retain the legacy Blink subtree until accessibility metadata is supplied");
            }
        }
        "button" => {
            // data-on-click is lowered below to an Interact wrapper. Accept it
            // here as the button's explicit action too, instead of incorrectly
            // marking the whole converted page for Blink fallback.
            if let Some(action) = legacy.attributes.get("data-action")
                .or_else(|| legacy.attributes.get("data-on-click")) {
                append_property(node, PropertyKey::Action, PropertyValue::String(action.clone()), BindingMode::Literal);
            } else {
                ctx.issue(&selector_for(legacy), IssueSeverity::ForceDeopt,
                    "native button submit / click behavior is not represented without an explicit action binding");
            }
            if legacy.attributes.contains_key("disabled") {
                append_property(node, PropertyKey::Disabled, PropertyValue::F32(1.0), BindingMode::Literal);
            }
        }
        "a" => {
            if let Some(href) = legacy.attributes.get("href") {
                append_property(node, PropertyKey::Action, PropertyValue::String(href.clone()), BindingMode::Literal);
            } else {
                ctx.issue(&selector_for(legacy), IssueSeverity::ForceDeopt,
                    "anchor has no href or action target");
            }
        }
        "path" => {
            if let Some(d) = legacy.attributes.get("d") {
                node.payload = Some(d.clone());
                append_property(node, PropertyKey::PathData, PropertyValue::String(d.clone()), BindingMode::Literal);
            } else {
                ctx.issue(&selector_for(legacy), IssueSeverity::ForceDeopt,
                    "SVG path has no path data");
            }
            for (name, key) in [("fill", PropertyKey::Background), ("stroke", PropertyKey::Color)] {
                if let Some(value) = legacy.attributes.get(name) {
                    if let Some(color) = parse_color(value) {
                        append_property(node, key, PropertyValue::Rgba(color), BindingMode::Literal);
                    } else {
                        ctx.issue(&selector_for(legacy), IssueSeverity::Approx,
                            format!("SVG {name} value could not be normalized"));
                    }
                }
            }
        }
        "svg" => {
            if let Some(width) = legacy.attributes.get("width").and_then(|v| parse_length(v)) {
                append_property(node, PropertyKey::SvgWidth, PropertyValue::F32(width), BindingMode::Literal);
            }
            if let Some(height) = legacy.attributes.get("height").and_then(|v| parse_length(v)) {
                append_property(node, PropertyKey::SvgHeight, PropertyValue::F32(height), BindingMode::Literal);
            }
            if let Some(view_box) = legacy.attributes.get("viewBox") {
                let values: Option<Vec<f32>> = view_box.split_whitespace().map(parse_number).collect();
                if let Some(values) = values.filter(|values| values.len() == 4) {
                    append_property(node, PropertyKey::ViewWidth, PropertyValue::F32(values[2]), BindingMode::Literal);
                    append_property(node, PropertyKey::ViewHeight, PropertyValue::F32(values[3]), BindingMode::Literal);
                } else {
                    ctx.issue(&selector_for(legacy), IssueSeverity::ForceDeopt, "SVG viewBox is malformed");
                }
            }
        }
        _ => {}
    }
}

fn convert_node(
    legacy: &LegacyNode,
    ctx: &mut ConversionContext<'_>,
    depth: usize,
    sibling_right_to_gap: bool,
    sibling_bottom_to_gap: bool,
    center_auto_margin: bool,
) -> Result<SceneNode, ConverterError> {
    if depth > 256 { return Err(ConverterError::RecursionLimit); }
    if legacy.node_type == LegacyNodeType::Text {
        let selector = selector_for(legacy);
        let style = resolve_style(legacy, ctx.stylesheet_index, &mut ctx.report);
        let mut text_node = SceneNode::new(NodeKind::Text)
            .with_payload(legacy.text.clone().unwrap_or_default());
        text_node.id = legacy.id.clone();
        add_normal_style(&mut text_node, &style, ctx);
        if let Some(intrinsic) = &legacy.intrinsic_size {
            if !intrinsic.width.is_finite() || !intrinsic.height.is_finite() {
                ctx.issue(&selector, IssueSeverity::ForceDeopt,
                    "Blink text intrinsic measurement is not finite");
            } else {
                append_property(&mut text_node, PropertyKey::IntrinsicWidth,
                    PropertyValue::F32(intrinsic.width), BindingMode::Literal);
                append_property(&mut text_node, PropertyKey::IntrinsicHeight,
                    PropertyValue::F32(intrinsic.height), BindingMode::Literal);
            }
        } else {
            ctx.issue(&selector, IssueSeverity::ForceDeopt,
                "text node has no Blink shaping / line-box measurement");
        }
        apply_state_styles(&mut text_node, legacy, &style, ctx);
        return Ok(text_node);
    }

    let selector = selector_for(legacy);
    if legacy.is_shadow_root {
        ctx.issue(&selector, IssueSeverity::ForceDeopt,
            "Shadow DOM tree/scoping is retained by Blink; a light-DOM snapshot is insufficient");
    }

    let style = resolve_style(legacy, ctx.stylesheet_index, &mut ctx.report);
    if style.normal.get("float").map(|d| d.value.as_str()).is_some_and(|v| v != "none") {
        ctx.issue(&selector, IssueSeverity::ForceDeopt, "CSS float has inline formatting-context semantics");
    }
    if style.normal.get("table-layout").map(|d| d.value.as_str()) == Some("auto") {
        ctx.issue(&selector, IssueSeverity::ForceDeopt, "table-layout:auto depends on the full table formatting algorithm");
    }
    if let Some(columns) = style.normal.get("grid-template-columns") {
        if !is_supported_equal_grid_tracks(&columns.value) {
            ctx.issue(&columns.selector, IssueSeverity::ForceDeopt,
                format!("grid-template-columns '{}' is outside the equal-fraction track subset", columns.value));
        }
    }
    if let Some(rows) = style.normal.get("grid-template-rows") {
        if !is_supported_equal_grid_tracks(&rows.value) {
            ctx.issue(&rows.selector, IssueSeverity::ForceDeopt,
                format!("grid-template-rows '{}' is outside the equal-fraction track subset", rows.value));
        }
    }
    if let Some(shrink) = style.normal.get("flex-shrink").and_then(|d| parse_number(&d.value)) {
        if (shrink - 1.0).abs() > f32::EPSILON {
            ctx.issue(&selector, IssueSeverity::ForceDeopt,
                "non-default flex-shrink requires the flex shrink algorithm");
        }
    }
    for property in ["flex-basis", "flex-wrap", "order", "align-content"] {
        if let Some(declaration) = style.normal.get(property) {
            let is_default = match property {
                "flex-wrap" => declaration.value == "nowrap",
                "order" => declaration.value == "0",
                _ => false,
            };
            if !is_default {
                ctx.issue(&declaration.selector, IssueSeverity::ForceDeopt,
                    format!("{property}: {} requires flex line/order distribution not implemented here", declaration.value));
            }
        }
    }
    for property in ["overflow", "overflow-x", "overflow-y"] {
        if let Some(declaration) = style.normal.get(property) {
            if !matches!(declaration.value.as_str(), "visible" | "hidden" | "clip") {
                ctx.issue(&declaration.selector, IssueSeverity::ForceDeopt,
                    format!("{property}: {} requires a scroll-container implementation", declaration.value));
            }
        }
    }
    if ["table", "thead", "tbody", "tfoot", "tr", "td", "th"].iter()
        .any(|tag| legacy.tag.eq_ignore_ascii_case(tag)) ||
        style.normal.get("display").is_some_and(|d| d.value.starts_with("table")) {
        ctx.issue(&selector, IssueSeverity::ForceDeopt,
            "HTML/CSS table formatting requires Blink's table layout algorithm");
    }

    let kind = node_kind(legacy, &style, ctx);
    if legacy.tag.eq_ignore_ascii_case("svg") &&
        legacy.children.iter().any(|child| !child.tag.eq_ignore_ascii_case("path") && child.node_type == LegacyNodeType::Element) {
        ctx.issue(&selector, IssueSeverity::ForceDeopt,
            "only SVG path children are lowered; other SVG geometry must remain on Blink");
    }

    let mut node = SceneNode::new(kind);
    node.id = legacy.id.clone();
    if matches!(kind, NodeKind::Text | NodeKind::Run) {
        node.payload = legacy.text.clone();
    }
    if kind == NodeKind::Image {
        node.payload = legacy.attributes.get("src").cloned();
        if node.payload.is_none() {
            ctx.issue(&selector, IssueSeverity::ForceDeopt, "img has no resolved src attribute");
        }
    }
    if kind == NodeKind::Path {
        node.payload = legacy.attributes.get("d").cloned();
    }
    add_normal_style(&mut node, &style, ctx);
    let semantic_role = match legacy.tag.to_ascii_lowercase().as_str() {
        "main" => Some("main"), "nav" => Some("nav"), "header" => Some("header"),
        "footer" => Some("footer"), "section" => Some("section"), "article" => Some("article"),
        "aside" => Some("aside"), "ul" | "ol" => Some("list"), "li" => Some("item"),
        _ => None,
    };
    if let Some(role) = semantic_role {
        append_property(&mut node, PropertyKey::Role, PropertyValue::String(role.into()), BindingMode::Literal);
    }
    add_element_attributes(&mut node, legacy, ctx);
    // Preserve only lightweight selector attributes required by the legacy JS
    // shim. They are metadata on the immutable scene node, not a mutable DOM.
    node.props.push(Property {
        key: PropertyKey::LegacyAttribute,
        value: PropertyValue::String(format!("tagName={}", legacy.tag)),
        binding: BindingMode::Literal,
    });
    for (name, value) in &legacy.attributes {
        if name.starts_with("data-") || matches!(name.as_str(), "name" | "value" | "class" | "autocomplete" | "aria-label" | "role") {
            node.props.push(Property {
                key: PropertyKey::LegacyAttribute,
                value: PropertyValue::String(format!("{name}={value}")),
                binding: BindingMode::Literal,
            });
        }
    }
    if !legacy.attributes.contains_key("class") && !legacy.classes.is_empty() {
        node.props.push(Property {
            key: PropertyKey::LegacyAttribute,
            value: PropertyValue::String(format!("class={}", legacy.classes.join(" "))),
            binding: BindingMode::Literal,
        });
    }
    if let Some(intrinsic) = &legacy.intrinsic_size {
        if !intrinsic.width.is_finite() || !intrinsic.height.is_finite() {
            ctx.issue(&selector, IssueSeverity::ForceDeopt, "Blink intrinsic measurement is not finite");
        } else {
            append_property(&mut node, PropertyKey::IntrinsicWidth, PropertyValue::F32(intrinsic.width), BindingMode::Literal);
            append_property(&mut node, PropertyKey::IntrinsicHeight, PropertyValue::F32(intrinsic.height), BindingMode::Literal);
        }
    }
    apply_state_styles(&mut node, legacy, &style, ctx);

    let row_parent = matches!(kind, NodeKind::Row);
    let col_parent = matches!(kind, NodeKind::Col | NodeKind::Form);
    let right_gap = if row_parent && !node.props.iter().any(|p|
        p.key == PropertyKey::Gap || p.key == PropertyKey::ColumnGap) {
        sibling_margin(&legacy.children, ctx.stylesheet_index, "margin-right")
    } else { None };
    let bottom_gap = if col_parent && !node.props.iter().any(|p|
        p.key == PropertyKey::Gap || p.key == PropertyKey::RowGap) {
        sibling_margin(&legacy.children, ctx.stylesheet_index, "margin-bottom")
    } else { None };
    if let Some(gap) = right_gap {
        append_property(&mut node, PropertyKey::ColumnGap, PropertyValue::F32(gap), BindingMode::Literal);
        ctx.issue(&selector, IssueSeverity::Info, "uniform sibling margin was lowered to column-gap");
    } else if let Some(gap) = bottom_gap {
        append_property(&mut node, PropertyKey::RowGap, PropertyValue::F32(gap), BindingMode::Literal);
        ctx.issue(&selector, IssueSeverity::Info, "uniform sibling margin was lowered to row-gap");
    }
    for (child_index, child) in legacy.children.iter().enumerate() {
        let mut child_report = ConversionReport::default();
        let child_style = resolve_style(child, ctx.stylesheet_index, &mut child_report);
        let has_grow = child_style.normal.get("flex-grow")
            .and_then(|declaration| parse_number(&declaration.value)).is_some_and(|weight| weight > 0.0);
        let has_auto_margin = horizontal_auto_mode(child, ctx.stylesheet_index).is_some();
        if (row_parent || col_parent) && (has_grow || has_auto_margin) &&
            !has_main_axis_basis(child, ctx.stylesheet_index, row_parent) {
            ctx.issue(&selector, IssueSeverity::ForceDeopt,
                "flex grow/auto-margin allocation needs a Blink intrinsic or explicit main-axis base size for each child");
        }
        let auto_mode = horizontal_auto_mode(child, ctx.stylesheet_index);
        let can_align_auto = auto_mode.is_some() && (row_parent || col_parent);
        let leading_spacer = row_parent && matches!(auto_mode, Some("center" | "end"));
        let trailing_spacer = row_parent && matches!(auto_mode, Some("center" | "start"));

        // An auto margin on the leading/trailing main axis becomes one grow
        // spacer; two auto margins become a pair around the item.
        if leading_spacer {
            let mut spacer = SceneNode::new(NodeKind::Spacer);
            append_property(&mut spacer, PropertyKey::Grow, PropertyValue::F32(1.0), BindingMode::Literal);
            node.children.push(spacer);
        }

        let last_child = child_index + 1 == legacy.children.len();
        let mut child_node = convert_node(
            child, ctx, depth + 1,
            right_gap.is_some() && !last_child,
            bottom_gap.is_some() && !last_child,
            can_align_auto,
        )?;
        if col_parent && can_align_auto && !child_node.props.iter().any(|property| property.key == PropertyKey::Align) {
            let align = auto_mode.unwrap_or("center");
            append_property(&mut child_node, PropertyKey::Align,
                PropertyValue::String(align.into()), BindingMode::Literal);
        }
        node.children.push(child_node);

        if trailing_spacer {
            let mut spacer = SceneNode::new(NodeKind::Spacer);
            append_property(&mut spacer, PropertyKey::Grow, PropertyValue::F32(1.0), BindingMode::Literal);
            node.children.push(spacer);
        }
    }

    if let Some(action) = legacy.attributes.get("data-on-click") {
        let mut interact = SceneNode::new(NodeKind::Interact);
        append_property(&mut interact, PropertyKey::Action, PropertyValue::String(action.clone()), BindingMode::Literal);
        interact.children.push(node);
        node = interact;
    }

    node = margin_wrapper(node, &style, sibling_right_to_gap, sibling_bottom_to_gap,
        center_auto_margin, ctx, &selector);
    Ok(gpu_wrappers(node, &style, ctx, &selector, legacy.position_context))
}

fn collect_legacy_ids(root: &SceneNode) -> BTreeMap<String, u32> {
    let mut result = BTreeMap::new();
    let mut stack = vec![root];
    let mut index = 0u32;
    while let Some(node) = stack.pop() {
        if let Some(id) = &node.id { result.insert(id.clone(), index); }
        index = index.saturating_add(1);
        for child in node.children.iter().rev() { stack.push(child); }
    }
    result
}

fn extract_theme(root: &mut SceneNode, inherited: &mut Vec<ThemeToken>) {
    let mut counts: BTreeMap<(PropertyKey, String), usize> = BTreeMap::new();
    let mut stack = vec![&*root];
    while let Some(node) = stack.pop() {
        for prop in &node.props {
            let namespace = match prop.key {
                PropertyKey::Background | PropertyKey::Color => "color",
                PropertyKey::Gap | PropertyKey::Pad => "space",
                PropertyKey::Radius => "radius",
                PropertyKey::FontSize | PropertyKey::Width | PropertyKey::Height => "size",
                PropertyKey::Shadow => "shadow",
                _ => continue,
            };
            let key = (prop.key, format!("{namespace}:{:?}", prop.value));
            *counts.entry(key).or_default() += 1;
        }
        for child in &node.children { stack.push(child); }
    }

    let mut token_index: HashMap<(PropertyKey, String), u32> = HashMap::new();
    for ((key, fingerprint), count) in counts {
        if count < 2 { continue; }
        let namespace = match key {
            PropertyKey::Background | PropertyKey::Color => ThemeNamespace::Color,
            PropertyKey::Gap | PropertyKey::Pad => ThemeNamespace::Space,
            PropertyKey::Radius => ThemeNamespace::Radius,
            PropertyKey::FontSize | PropertyKey::Width | PropertyKey::Height => ThemeNamespace::Size,
            PropertyKey::Shadow => ThemeNamespace::Shadow,
            _ => continue,
        };
        let name = format!("token_{}", inherited.len());
        let target = fingerprint.split_once(':').map(|(_, v)| v).unwrap_or("");
        let mut found = None;
        let mut pending = vec![&*root];
        while let Some(node) = pending.pop() {
            if let Some(prop) = node.props.iter().find(|prop| prop.key == key && format!("{:?}", prop.value) == target) {
                found = Some(prop.value.clone());
                break;
            }
            for child in &node.children { pending.push(child); }
        }
        if let Some(value) = found {
            let index = inherited.len() as u32;
            inherited.push(ThemeToken { namespace, name, value });
            token_index.insert((key, fingerprint), index);
        }
    }

    let mut pending = vec![root];
    while let Some(node) = pending.pop() {
        for prop in &mut node.props {
            let namespace = match prop.key {
                PropertyKey::Background | PropertyKey::Color => "color",
                PropertyKey::Gap | PropertyKey::Pad => "space",
                PropertyKey::Radius => "radius",
                PropertyKey::FontSize | PropertyKey::Width | PropertyKey::Height => "size",
                PropertyKey::Shadow => "shadow",
                _ => continue,
            };
            let fingerprint = format!("{namespace}:{:?}", prop.value);
            if let Some(index) = token_index.get(&(prop.key, fingerprint)) {
                prop.value = PropertyValue::TokenRef(*index);
                prop.binding = BindingMode::Token;
            }
        }
        for child in &mut node.children { pending.push(child); }
    }
}

fn report_unsupported(index: &StylesheetIndex, ctx: &mut ConversionContext<'_>) {
    for construct in &index.unsupported {
        let severity = match construct.construct.as_str() {
            "float" | ":has()" | "@container" | "Shadow-DOM" | "dynamic ::before" |
            "@keyframes" | "@keyframes complex" | "dynamic-state-selectors" |
            "computed-style-only-snapshot" | "text-shaping-not-exported" => IssueSeverity::ForceDeopt,
            _ => IssueSeverity::Approx,
        };
        ctx.issue(&construct.selector, severity, format!("{}: {}", construct.construct, construct.detail));
    }
    for missing in index.missing_external() {
        ctx.issue("*", IssueSeverity::ForceDeopt,
            format!("required external stylesheet {missing} was not included in the Blink snapshot"));
    }
}

fn finalize(
    root: SceneNode,
    mut context: ConversionContext<'_>,
) -> Result<ConvertedPage, ConverterError> {
    let mut resolved = ResolvedDocument {
        root, theme: context.theme, signals: context.signals,
    };
    extract_theme(&mut resolved.root, &mut resolved.theme);
    resolved.validate().map_err(|error| ConverterError::InvalidResolvedDocument(format!("{error:?}")))?;
    let legacy_id_map = collect_legacy_ids(&resolved.root);
    let source_text = resolved.format_canonical_source();
    let sgbin = write_sgbin(&resolved)?;
    let deopt_score = context.report.issues.iter().map(|issue| match issue.severity {
        IssueSeverity::Info => 1, IssueSeverity::Approx => 10, IssueSeverity::ForceDeopt => 100,
    }).fold(0u32, u32::saturating_add);
    Ok(ConvertedPage {
        resolved, sgbin, source_text, legacy_id_map,
        class_state_map: context.class_state_map,
        signal_names: context.state_signals.into_iter().collect(),
        report: context.report, deopt_score,
    })
}

/// Compatibility entry point for the legacy HTML/CSS projection pipeline.
///
/// `snapshot` must already be a Blink-produced tree with matched,
/// computed CSS declarations in `LegacyNode::declarations`. This crate
/// intentionally does not parse source HTML or re-run CSS matching; that work
/// belongs to Blink as required by the UI-AI architecture.
pub fn convert_html_css(snapshot: &BlinkPageSnapshot) -> Result<ConvertedPage, ConverterError> {
    convert_page(snapshot)
}

pub fn convert_page(snapshot: &BlinkPageSnapshot) -> Result<ConvertedPage, ConverterError> {
    convert_page_with_context(snapshot, &InheritedContext::default())
}

pub fn convert_page_with_context(
    snapshot: &BlinkPageSnapshot,
    inherited: &InheritedContext,
) -> Result<ConvertedPage, ConverterError> {
    let mut context = ConversionContext::new(&snapshot.stylesheet_index, inherited);
    report_unsupported(&snapshot.stylesheet_index, &mut context);
    let root = convert_node(&snapshot.root, &mut context, 0, false, false, false)?;
    finalize(root, context)
}

/// Convert a fragment after Blink has parsed it and resolved the applicable
/// stylesheet set. fragment_html is a Blink snapshot, not an unparsed string.
pub fn convert_html_fragment(
    fragment_html: &BlinkFragmentSnapshot,
    inherited_ctx: &InheritedContext,
    stylesheet_index: &StylesheetIndex,
) -> Result<ConvertedPage, ConverterError> {
    let mut context = ConversionContext::new(stylesheet_index, inherited_ctx);
    report_unsupported(stylesheet_index, &mut context);
    let root = convert_node(&fragment_html.root, &mut context, 0, false, false, false)?;
    finalize(root, context)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn priority(important: bool, specificity: Specificity, order: u64) -> CascadePriority {
        CascadePriority { important, origin: StyleOrigin::Author, specificity, layered: false, layer_order: 0, source_order: order }
    }
    fn declaration(property: &str, value: &str, selector: &str, priority: CascadePriority) -> MatchedDeclaration {
        MatchedDeclaration {
            property: property.into(), value: value.into(), selector: selector.into(), priority,
            pseudo_state: None, state_class: None, stylesheet_id: None,
        }
    }

    #[test]
    fn cascade_respects_important_specificity_and_source_order() {
        let mut node = LegacyNode::element("div");
        node.declarations = vec![
            declaration("color", "red", ".tile", priority(false, Specificity { class_attr_pseudo: 1, ..Default::default() }, 8)),
            declaration("color", "blue", "#main", priority(false, Specificity { id: 1, ..Default::default() }, 1)),
            declaration("color", "green", "div", priority(false, Specificity { tag: 1, ..Default::default() }, 99)),
            declaration("color", "white", ".important", priority(true, Specificity { class_attr_pseudo: 1, ..Default::default() }, 0)),
        ];
        let style = resolve_style(&node, &StylesheetIndex::default(), &mut ConversionReport::default());
        assert_eq!(style.normal.get("color").expect("winner").value, "white");
        node.declarations.pop();
        let style = resolve_style(&node, &StylesheetIndex::default(), &mut ConversionReport::default());
        assert_eq!(style.normal.get("color").expect("winner").value, "blue");
    }

    #[test]
    fn sibling_margin_is_lowered_to_parent_gap() {
        let mut root = LegacyNode::element("div");
        root.declarations.push(declaration("display", "flex", "div", priority(false, Specificity::default(), 0)));
        for _ in 0..2 {
            let mut child = LegacyNode::element("div");
            child.declarations.push(declaration("margin-right", "8px", ".child",
                priority(false, Specificity::default(), 1)));
            root.children.push(child);
        }
        let result = convert_page(&BlinkPageSnapshot { root, stylesheet_index: StylesheetIndex::default() }).expect("convert");
        assert!(result.resolved.root.props.iter().any(|prop|
            prop.key == PropertyKey::Gap && prop.value == PropertyValue::F32(8.0)));
        assert!(result.report.issues.iter().any(|issue| issue.reason.contains("lowered to the parent gap")));
    }

    #[test]
    fn asymmetric_margin_becomes_explicit_padding_wrapper() {
        let mut node = LegacyNode::element("div");
        node.declarations = vec![
            declaration("margin-top", "2px", ".card", priority(false, Specificity::default(), 0)),
            declaration("margin-right", "4px", ".card", priority(false, Specificity::default(), 1)),
            declaration("margin-bottom", "6px", ".card", priority(false, Specificity::default(), 2)),
            declaration("margin-left", "8px", ".card", priority(false, Specificity::default(), 3)),
        ];
        let result = convert_page(&BlinkPageSnapshot { root: node, stylesheet_index: StylesheetIndex::default() }).expect("convert");
        assert_eq!(result.resolved.root.kind, NodeKind::Box);
        assert!(result.report.issues.iter().any(|issue|
            issue.severity == IssueSeverity::Approx && issue.reason.contains("padding wrapper")));
        assert!(matches!(result.resolved.root.props.iter().find(|prop| prop.key == PropertyKey::Pad).map(|p| &p.value),
            Some(PropertyValue::String(value)) if value == "2px 4px 6px 8px"));
    }

    #[test]
    fn margin_auto_and_unsupported_lengths_never_disappear_silently() {
        let mut node = LegacyNode::element("div");
        node.declarations.push(declaration("margin-top", "calc(100% - 2px)", ".card",
            priority(false, Specificity::default(), 0)));
        let result = convert_page(&BlinkPageSnapshot { root: node, stylesheet_index: StylesheetIndex::default() }).expect("convert");
        assert!(result.report.force_deopt_count() > 0);
    }

    #[test]
    fn pseudo_and_class_state_become_signals() {
        let mut node = LegacyNode::element("button");
        node.id = Some("toggle".into());
        node.classes.push("open".into());
        let mut hover = declaration("opacity", "0.5", "button:hover",
            priority(false, Specificity { class_attr_pseudo: 1, ..Default::default() }, 1));
        hover.pseudo_state = Some(PseudoState::Hover);
        let mut class_state = declaration("background-color", "#ff0000", ".drawer.open",
            priority(false, Specificity { class_attr_pseudo: 2, ..Default::default() }, 2));
        class_state.state_class = Some("open".into());
        node.declarations = vec![hover, class_state];
        let result = convert_page(&BlinkPageSnapshot { root: node, stylesheet_index: StylesheetIndex::default() }).expect("convert");
        assert_eq!(result.class_state_map.bindings.len(), 1);
        assert!(result.resolved.root.props.iter().any(|prop| matches!(prop.binding, BindingMode::Signal(_))));
        assert_eq!(result.resolved.signals.len(), 2);
    }

    #[test]
    fn excluded_constructs_are_force_deopt_not_silent_drops() {
        let mut node = LegacyNode::element("div");
        node.declarations.push(declaration("float", "left", ".floated", priority(false, Specificity::default(), 0)));
        node.is_shadow_root = true;
        let mut index = StylesheetIndex::default();
        index.unsupported.push(UnsupportedConstruct {
            selector: ".card:has(img)".into(), construct: ":has()".into(), detail: "relational selector".into(),
        });
        let result = convert_page(&BlinkPageSnapshot { root: node, stylesheet_index: index }).expect("convert with fallback report");
        assert!(result.report.force_deopt_count() >= 3);
        assert!(result.deopt_score >= 300);
    }

    #[test]
    fn fragment_conversion_uses_supplied_inherited_signals_and_stylesheet_index() {
        let fragment = BlinkFragmentSnapshot { root: LegacyNode::element("section") };
        let inherited = InheritedContext {
            theme: Vec::new(),
            signals: vec![Signal { kind: SignalKind::Bool, easing: EasingFunction::Linear,
                source_signal: 0, params: [0.0; 3], current_value: 1.0 }],
        };
        let result = convert_html_fragment(&fragment, &inherited, &StylesheetIndex::default()).expect("fragment");
        assert_eq!(result.resolved.signals.len(), 1);
    }

    
    #[test]
    fn data_on_click_is_an_explicit_action_for_converted_buttons() {
        let mut button = LegacyNode::element("button");
        button.id = Some("increment".into());
        button.attributes.insert("data-on-click".into(), "increment".into());

        let converted = convert_page(&BlinkPageSnapshot {
            root: button,
            stylesheet_index: StylesheetIndex::default(),
        }).expect("convert button with data-on-click");

        assert_eq!(converted.report.force_deopt_count(), 0);
        assert_eq!(converted.resolved.root.kind, NodeKind::Interact);
        assert_eq!(
            converted.resolved.root.props.iter().find(|prop| prop.key == PropertyKey::Action)
                .map(|prop| &prop.value),
            Some(&PropertyValue::String("increment".into())),
        );
        let button = &converted.resolved.root.children[0];
        assert_eq!(button.kind, NodeKind::Button);
        assert!(button.props.iter().any(|prop|
            prop.key == PropertyKey::Action &&
            prop.value == PropertyValue::String("increment".into())));
    }
}