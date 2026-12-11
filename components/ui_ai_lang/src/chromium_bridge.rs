// Copyright 2026
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#![forbid(unsafe_code)]

//! Hybrid Chromium admission/deoptimization policy and hydrated-scene cache.
//! Blink supplies MIME, origin/path, conversion diagnostics, shared flags and
//! preserved form/scroll state. Disk persistence and mmap belong to the C++
//! document host; this module owns deterministic policy/state semantics.

use std::collections::BTreeMap;

use crate::html_css_converter::{ConversionReport, IssueSeverity};
use crate::hybrid_scene::{HybridError, HybridScene};
use crate::sgbin::{SceneGraphView, SgbinParseError};
use crate::sgbin_writer::{write_sgbin, SgbinWriteError};

pub const SITE_POLICY_TTL_MS: u64 = 7 * 24 * 60 * 60 * 1000;
pub const HYDRATION_STABLE_MS: u64 = 150;

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct SitePolicyKey {
    pub origin: String,
    pub path_prefix: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SitePolicy {
    PreferBlink,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SitePolicyEntry {
    pub key: SitePolicyKey,
    pub policy: SitePolicy,
    pub expires_at_ms: u64,
}

#[derive(Clone, Debug, Default)]
pub struct SitePolicyCache {
    entries: BTreeMap<SitePolicyKey, SitePolicyEntry>,
}

impl SitePolicyCache {
    pub fn new() -> Self { Self::default() }

    pub fn mark_prefer_blink(
        &mut self,
        origin: impl Into<String>,
        path_prefix: impl Into<String>,
        now_ms: u64,
    ) {
        let key = SitePolicyKey {
            origin: normalize_origin(&origin.into()),
            path_prefix: normalize_path_prefix(&path_prefix.into()),
        };
        let entry = SitePolicyEntry {
            key: key.clone(),
            policy: SitePolicy::PreferBlink,
            expires_at_ms: now_ms.saturating_add(SITE_POLICY_TTL_MS),
        };
        self.entries.insert(key, entry);
    }

    /// Longest matching prefix for the same origin wins. Expired entries are
    /// removed during lookup so a stale PreferBlink decision cannot persist.
    pub fn policy_for(
        &mut self,
        origin: &str,
        pathname: &str,
        now_ms: u64,
    ) -> Option<SitePolicy> {
        self.entries.retain(|_, entry| entry.expires_at_ms > now_ms);
        let origin = normalize_origin(origin);
        let pathname = normalize_path_prefix(pathname);
        self.entries.iter()
            .filter(|(key, _)| key.origin == origin &&
                path_prefix_matches(&pathname, &key.path_prefix))
            .max_by_key(|(key, _)| key.path_prefix.len())
            .map(|(_, entry)| entry.policy)
    }

    pub fn purge_expired(&mut self, now_ms: u64) {
        self.entries.retain(|_, entry| entry.expires_at_ms > now_ms);
    }

    pub fn len(&self) -> usize { self.entries.len() }
    pub fn is_empty(&self) -> bool { self.entries.is_empty() }

    /// Stable, versioned persistence format consumed by the Chromium host.
    /// Each row is: version, expiry, origin hex, path hex, separated by tabs.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = b"UIAI_POLICY_V1\n".to_vec();
        for entry in self.entries.values() {
            if entry.expires_at_ms == 0 { continue; }
            let origin = hex_encode(entry.key.origin.as_bytes());
            let path = hex_encode(entry.key.path_prefix.as_bytes());
            let row = format!("1\t{}\t{}\t{}\n", entry.expires_at_ms, origin, path);
            out.extend_from_slice(row.as_bytes());
        }
        out
    }

    pub fn decode(bytes: &[u8], now_ms: u64) -> Result<Self, PolicyCacheError> {
        let text = std::str::from_utf8(bytes).map_err(|_| PolicyCacheError::InvalidUtf8)?;
        let mut lines = text.lines();
        if lines.next() != Some("UIAI_POLICY_V1") {
            return Err(PolicyCacheError::UnsupportedVersion);
        }
        let mut cache = Self::new();
        for line in lines {
            let fields: Vec<&str> = line.split('\t').collect();
            if fields.len() != 4 || fields[0] != "1" {
                return Err(PolicyCacheError::MalformedEntry);
            }
            let expires_at_ms = fields[1].parse::<u64>()
                .map_err(|_| PolicyCacheError::MalformedEntry)?;
            if expires_at_ms <= now_ms { continue; }
            let origin = String::from_utf8(hex_decode(fields[2])?)
                .map_err(|_| PolicyCacheError::InvalidUtf8)?;
            let path = String::from_utf8(hex_decode(fields[3])?)
                .map_err(|_| PolicyCacheError::InvalidUtf8)?;
            let key = SitePolicyKey {
                origin: normalize_origin(&origin),
                path_prefix: normalize_path_prefix(&path),
            };
            cache.entries.insert(key.clone(), SitePolicyEntry {
                key, policy: SitePolicy::PreferBlink, expires_at_ms,
            });
        }
        Ok(cache)
    }
}

fn normalize_origin(origin: &str) -> String {
    origin.trim().trim_end_matches('/').to_ascii_lowercase()
}
fn normalize_path_prefix(path: &str) -> String {
    let path = path.split(['?', '#']).next().unwrap_or("/");
    if path.is_empty() { return "/".to_owned(); }
    let mut path = path.to_owned();
    if !path.starts_with('/') { path.insert(0, '/'); }
    if path.len() > 1 { path = path.trim_end_matches('/').to_owned(); }
    path
}
fn path_prefix_matches(path: &str, prefix: &str) -> bool {
    prefix == "/" || path == prefix ||
        (path.starts_with(prefix) && path.as_bytes().get(prefix.len()) == Some(&b'/'))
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
fn hex_decode(value: &str) -> Result<Vec<u8>, PolicyCacheError> {
    if value.len() % 2 != 0 { return Err(PolicyCacheError::MalformedEntry); }
    let mut output = Vec::with_capacity(value.len() / 2);
    for pair in value.as_bytes().chunks_exact(2) {
        let decode = |digit: u8| match digit {
            b'0'..=b'9' => Some(digit - b'0'),
            b'a'..=b'f' => Some(digit - b'a' + 10),
            b'A'..=b'F' => Some(digit - b'A' + 10),
            _ => None,
        };
        let hi = decode(pair[0]).ok_or(PolicyCacheError::MalformedEntry)?;
        let lo = decode(pair[1]).ok_or(PolicyCacheError::MalformedEntry)?;
        output.push((hi << 4) | lo);
    }
    Ok(output)
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PolicyCacheError {
    UnsupportedVersion,
    InvalidUtf8,
    MalformedEntry,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DeoptReason {
    PreferBlinkRecent,
    FeatureDisabled,
    ForceDeopt { issue_count: usize },
    RuntimeTrap,
    InvalidSgbin,
    UnsupportedMime(String),
    ConversionFailed,
    RendererCapabilityMissing,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum UiAiMode {
    Probing,
    SgbinFastPath,
    BlinkFallback(DeoptReason),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DocumentMime {
    NativeSgbin,
    NativeSource,
    Html,
    Other,
}

impl DocumentMime {
    pub fn parse(mime: &str) -> Self {
        let essence = mime.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
        match essence.as_str() {
            "application/vnd.uiai+sgbin" => Self::NativeSgbin,
            "text/uiai" => Self::NativeSource,
            "text/html" | "application/xhtml+xml" => Self::Html,
            _ => Self::Other,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct PreservedPageState {
    pub form_values: BTreeMap<String, String>,
    pub scroll_x: f64,
    pub scroll_y: f64,
    pub focused_element_id: Option<String>,
    pub selection_start: Option<u32>,
    pub selection_end: Option<u32>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DeoptTransition {
    pub reason: DeoptReason,
    pub preserved_state: PreservedPageState,
    pub cache_updated: bool,
}

#[derive(Clone, Debug)]
pub struct UiAiModeStateMachine {
    mode: UiAiMode,
    origin: String,
    pathname: String,
    engine_enabled: bool,
}

impl UiAiModeStateMachine {
    pub fn new(origin: impl Into<String>, pathname: impl Into<String>) -> Self {
        Self {
            mode: UiAiMode::Probing,
            origin: normalize_origin(&origin.into()),
            pathname: normalize_path_prefix(&pathname.into()),
            engine_enabled: false,
        }
    }

    pub fn mode(&self) -> &UiAiMode { &self.mode }
    pub fn origin(&self) -> &str { &self.origin }
    pub fn pathname(&self) -> &str { &self.pathname }

    pub fn decide(
        &mut self,
        mime: &str,
        enable_uiai_engine: bool,
        conversion_report: Option<&ConversionReport>,
        site_policy_cache: &mut SitePolicyCache,
        now_ms: u64,
    ) -> &UiAiMode {
        self.decide_with_force_deopt_count(
            mime, enable_uiai_engine,
            conversion_report.map(ConversionReport::force_deopt_count),
            site_policy_cache, now_ms,
        )
    }

    pub fn decide_with_force_deopt_count(
        &mut self,
        mime: &str,
        enable_uiai_engine: bool,
        force_deopt_count: Option<usize>,
        site_policy_cache: &mut SitePolicyCache,
        now_ms: u64,
    ) -> &UiAiMode {
        self.engine_enabled = enable_uiai_engine;
        self.mode = match DocumentMime::parse(mime) {
            DocumentMime::NativeSgbin | DocumentMime::NativeSource => UiAiMode::SgbinFastPath,
            DocumentMime::Html => {
                if !enable_uiai_engine {
                    UiAiMode::BlinkFallback(DeoptReason::FeatureDisabled)
                } else if site_policy_cache.policy_for(
                    &self.origin, &self.pathname, now_ms,
                ) == Some(SitePolicy::PreferBlink) {
                    UiAiMode::BlinkFallback(DeoptReason::PreferBlinkRecent)
                } else if let Some(force_count) = force_deopt_count {
                    if force_count > 0 {
                        UiAiMode::BlinkFallback(DeoptReason::ForceDeopt {
                            issue_count: force_count,
                        })
                    } else {
                        UiAiMode::SgbinFastPath
                    }
                } else {
                    UiAiMode::BlinkFallback(DeoptReason::ConversionFailed)
                }
            }
            DocumentMime::Other => UiAiMode::BlinkFallback(
                DeoptReason::UnsupportedMime(mime.to_owned()),
            ),
        };
        &self.mode
    }

    /// Mid-session trap path. shared_flags[2] is the ABI contract with JS.
    /// Blink supplies form/scroll state before the fast path is discarded.
    pub fn observe_shared_flags(
        &mut self,
        shared_flags: &[u32],
        cache: &mut SitePolicyCache,
        now_ms: u64,
        preserved_state: PreservedPageState,
    ) -> Option<DeoptTransition> {
        if shared_flags.get(2).copied() != Some(1) ||
            self.mode != UiAiMode::SgbinFastPath {
            return None;
        }
        cache.mark_prefer_blink(
            self.origin.clone(), self.pathname.clone(), now_ms,
        );
        let reason = DeoptReason::RuntimeTrap;
        self.mode = UiAiMode::BlinkFallback(reason.clone());
        Some(DeoptTransition {
            reason, preserved_state, cache_updated: true,
        })
    }

    pub fn deopt(
        &mut self,
        reason: DeoptReason,
        preserved_state: PreservedPageState,
        cache: Option<&mut SitePolicyCache>,
        now_ms: u64,
    ) -> DeoptTransition {
        let cache_updated = if let Some(cache) = cache {
            cache.mark_prefer_blink(
                self.origin.clone(), self.pathname.clone(), now_ms,
            );
            true
        } else { false };
        self.mode = UiAiMode::BlinkFallback(reason.clone());
        DeoptTransition { reason, preserved_state, cache_updated }
    }

    pub fn reset_for_navigation(&mut self, origin: &str, pathname: &str) {
        self.origin = normalize_origin(origin);
        self.pathname = normalize_path_prefix(pathname);
        self.mode = UiAiMode::Probing;
        self.engine_enabled = false;
    }
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct HydratedSnapshotKey {
    pub partition_key: String,
    pub pathname: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct HydratedSnapshot {
    pub key: HydratedSnapshotKey,
    pub bytes: Vec<u8>,
    pub created_at_ms: u64,
    pub scene_fingerprint: u64,
}

#[derive(Clone, Debug, Default)]
pub struct HydratedSnapshotCache {
    snapshots: BTreeMap<HydratedSnapshotKey, HydratedSnapshot>,
}

impl HydratedSnapshotCache {
    pub fn insert(&mut self, mut snapshot: HydratedSnapshot) {
        // Normalize on both insertion and lookup, so /app, /app/ and
        // /app?query=... resolve to the same partitioned cache entry.
        snapshot.key.pathname = normalize_path_prefix(&snapshot.key.pathname);
        self.snapshots.insert(snapshot.key.clone(), snapshot);
    }

    pub fn get(&self, partition_key: &str, pathname: &str) -> Option<&HydratedSnapshot> {
        let key = HydratedSnapshotKey {
            partition_key: partition_key.to_owned(),
            pathname: normalize_path_prefix(pathname),
        };
        self.snapshots.get(&key)
    }

    pub fn remove(&mut self, partition_key: &str, pathname: &str) -> Option<HydratedSnapshot> {
        self.snapshots.remove(&HydratedSnapshotKey {
            partition_key: partition_key.to_owned(),
            pathname: normalize_path_prefix(pathname),
        })
    }

    pub fn len(&self) -> usize { self.snapshots.len() }
    pub fn is_empty(&self) -> bool { self.snapshots.is_empty() }
}

#[derive(Clone, Debug, Default)]
pub struct HydrationStabilityTracker {
    fingerprint: Option<u64>,
    stable_since_ms: Option<u64>,
    idle_observed: bool,
}

impl HydrationStabilityTracker {
    pub fn observe_tree(&mut self, fingerprint: u64, now_ms: u64) -> bool {
        if self.fingerprint != Some(fingerprint) {
            self.fingerprint = Some(fingerprint);
            self.stable_since_ms = Some(now_ms);
            self.idle_observed = false;
            return false;
        }
        self.is_hydrated(now_ms)
    }

    pub fn observe_request_idle_callback(&mut self) {
        self.idle_observed = true;
    }

    pub fn is_hydrated(&self, now_ms: u64) -> bool {
        // Idle is only a completion signal for a scene we have actually
        // observed. A requestIdleCallback before first scene creation must not
        // create an empty/partial App Shell snapshot.
        self.fingerprint.is_some() &&
            (self.idle_observed || self.stable_since_ms
                .is_some_and(|start| now_ms.saturating_sub(start) >= HYDRATION_STABLE_MS))
    }

    pub fn fingerprint(&self) -> Option<u64> { self.fingerprint }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SnapshotError {
    Hybrid(String),
    Write(String),
    InvalidSgbin(String),
}

impl From<HybridError> for SnapshotError {
    fn from(value: HybridError) -> Self { Self::Hybrid(format!("{value:?}")) }
}
impl From<SgbinWriteError> for SnapshotError {
    fn from(value: SgbinWriteError) -> Self { Self::Write(format!("{value:?}")) }
}
impl From<SgbinParseError> for SnapshotError {
    fn from(value: SgbinParseError) -> Self { Self::InvalidSgbin(format!("{value:?}")) }
}

/// Flatten base SGBIN + current HybridScene overlay into a standalone SGB1.
pub fn snapshot_hydrated_scene(scene: &HybridScene<'_>) -> Result<Vec<u8>, SnapshotError> {
    let document = scene.flatten_resolved_document()?;
    let bytes = write_sgbin(&document)?;
    SceneGraphView::parse_zero_copy(&bytes)?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hybrid_scene::{compute_layout_hybrid, PatchAction};
    use crate::sgbin_writer::write_sgbin;
    use crate::{NodeKind, ResolvedDocument, SceneNode};

    fn clean_report(force_deopt: bool) -> ConversionReport {
        ConversionReport {
            issues: if force_deopt {
                vec![crate::html_css_converter::ConversionIssue {
                    selector: "div.float".into(),
                    legacy_node_id: Some("card".into()),
                    severity: IssueSeverity::ForceDeopt,
                    reason: "float".into(),
                }]
            } else { Vec::new() },
        }
    }

    #[test]
    fn native_mimes_always_select_the_fast_path() {
        let mut cache = SitePolicyCache::new();
        cache.mark_prefer_blink("https://example.test", "/", 0);
        let mut machine = UiAiModeStateMachine::new("https://example.test", "/");
        assert_eq!(
            machine.decide("application/vnd.uiai+sgbin", false, None, &mut cache, 1),
            &UiAiMode::SgbinFastPath
        );
        assert_eq!(
            machine.decide("text/uiai; charset=utf-8", false, None, &mut cache, 1),
            &UiAiMode::SgbinFastPath
        );
    }

    #[test]
    fn html_force_deopt_falls_back_before_first_frame() {
        let mut machine = UiAiModeStateMachine::new("https://example.test", "/app");
        let mut cache = SitePolicyCache::new();
        assert_eq!(
            machine.decide("text/html", true, Some(&clean_report(true)), &mut cache, 10),
            &UiAiMode::BlinkFallback(DeoptReason::ForceDeopt { issue_count: 1 })
        );
    }

    #[test]
    fn recent_runtime_deopt_is_persisted_for_seven_days() {
        let now = 1000;
        let mut cache = SitePolicyCache::new();
        let mut machine = UiAiModeStateMachine::new("https://example.test", "/app/settings");
        assert_eq!(
            machine.decide("text/html", true, Some(&clean_report(false)), &mut cache, now),
            &UiAiMode::SgbinFastPath
        );
        let state = PreservedPageState {
            form_values: BTreeMap::from([("email".into(), "a@example.test".into())]),
            scroll_x: 0.0, scroll_y: 780.0,
            focused_element_id: Some("email".into()),
            selection_start: Some(2), selection_end: Some(2),
        };
        let transition = machine.observe_shared_flags(&[0, 0, 1], &mut cache, now, state.clone())
            .expect("deopt");
        assert_eq!(transition.preserved_state, state);
        assert!(transition.cache_updated);
        assert_eq!(
            cache.policy_for("https://example.test", "/app/settings/profile", now + 5),
            Some(SitePolicy::PreferBlink)
        );
        assert_eq!(
            cache.policy_for("https://example.test", "/app/settings", now + SITE_POLICY_TTL_MS + 1),
            None
        );
    }

    #[test]
    fn site_policy_cache_roundtrips_and_prefers_longest_prefix() {
        let mut cache = SitePolicyCache::new();
        cache.mark_prefer_blink("https://example.test/", "/", 100);
        cache.mark_prefer_blink("https://example.test", "/admin", 100);
        let bytes = cache.encode();
        let mut loaded = SitePolicyCache::decode(&bytes, 101).expect("decode");
        assert_eq!(loaded.policy_for("https://example.test", "/admin/users", 101), Some(SitePolicy::PreferBlink));
        assert_eq!(loaded.policy_for("https://example.test", "/app", 101), Some(SitePolicy::PreferBlink));
        assert!(SitePolicyCache::decode(&bytes, 100 + SITE_POLICY_TTL_MS + 1)
            .expect("expired cache").is_empty());
    }

    #[test]
    fn hydrated_snapshot_flattens_overlay_and_roundtrips_sgbin() {
        let mut root = SceneNode::new(NodeKind::Col);
        root.id = Some("root".into());
        let mut original = SceneNode::new(NodeKind::Box);
        original.id = Some("old".into());
        root.children.push(original);
        let base = write_sgbin(&ResolvedDocument::new(root)).expect("base");
        let view = SceneGraphView::parse_zero_copy(&base).expect("view");
        let mut scene = HybridScene::new(view);
        let mut replacement = SceneNode::new(NodeKind::Text).with_payload("hydrated");
        replacement.id = Some("new".into());
        let overlay = scene.insert_overlay(replacement, vec![]).expect("overlay");
        scene.set_patch(1, PatchAction::Replace(overlay)).expect("replace");
        let snapshot = snapshot_hydrated_scene(&scene).expect("snapshot");
        let parsed = SceneGraphView::parse_zero_copy(&snapshot).expect("roundtrip");
        assert_eq!(parsed.nodes().len(), 2);
        assert_eq!(parsed.node_id(parsed.node(1).unwrap()), Some("new"));
        assert_eq!(parsed.node(1).unwrap().payload, Some("hydrated"));
        assert!(compute_layout_hybrid(&scene, crate::layout::Constraints::default()).is_ok());
    }

    #[test]
    fn hydration_requires_150ms_stability_or_idle() {
        let mut tracker = HydrationStabilityTracker::default();
        assert!(!tracker.observe_tree(7, 100));
        assert!(!tracker.observe_tree(7, 249));
        assert!(tracker.observe_tree(7, 250));
        tracker.observe_tree(8, 251);
        tracker.observe_request_idle_callback();
        assert!(tracker.is_hydrated(252));
    }

    #[test]
    fn request_idle_before_first_scene_does_not_mark_hydrated() {
        let mut tracker = HydrationStabilityTracker::default();
        tracker.observe_request_idle_callback();
        assert!(!tracker.is_hydrated(100));
        assert!(!tracker.observe_tree(1, 101));
        assert!(tracker.is_hydrated(101));
    }

    #[test]
    fn hydrated_snapshot_cache_normalizes_path_on_insert_and_lookup() {
        let mut cache = HydratedSnapshotCache::default();
        cache.insert(HydratedSnapshot {
            key: HydratedSnapshotKey {
                partition_key: "profile-A".into(),
                pathname: "/app/".into(),
            },
            bytes: vec![1, 2, 3],
            created_at_ms: 10,
            scene_fingerprint: 99,
        });
        assert_eq!(cache.get("profile-A", "/app?theme=dark")
            .map(|snapshot| snapshot.bytes.as_slice()), Some(&[1, 2, 3][..]));
        assert!(cache.get("profile-B", "/app").is_none());
    }
}
