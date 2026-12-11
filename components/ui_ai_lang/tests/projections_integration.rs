// Copyright 2026
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#![forbid(unsafe_code)]

use ui_ai_lang::html_css_converter::{
    convert_html_css, BlinkPageSnapshot, IntrinsicSize, LegacyNode, StylesheetIndex,
};
use ui_ai_lang::hybrid_scene::HybridScene;
use ui_ai_lang::js_bridge::RuntimeState;
use ui_ai_lang::layout::{compute_layout, Constraints};
use ui_ai_lang::projections::{
    apply_autofill_values, queue_autofill_values, ProjectionSnapshot,
};
use ui_ai_lang::sgbin::SceneGraphView;
use ui_ai_lang::sgbin_writer::write_sgbin;

fn measured_text(text: &str, width: f32) -> LegacyNode {
    let mut node = LegacyNode::text(text);
    node.intrinsic_size = Some(IntrinsicSize { width, height: 20.0 });
    node
}

fn measured_element(tag: &str, width: f32, height: f32) -> LegacyNode {
    let mut node = LegacyNode::element(tag);
    node.intrinsic_size = Some(IntrinsicSize { width, height });
    node
}

fn login_article_snapshot() -> BlinkPageSnapshot {
    let mut body = measured_element("body", 760.0, 900.0);

    let mut nav = measured_element("nav", 740.0, 44.0);
    nav.id = Some("top-navigation".into());
    let mut home_link = LegacyNode::element("a").attr("href", "/");
    home_link.children.push(measured_text("Home", 42.0));
    nav.children.push(home_link);
    body.children.push(nav);

    let mut main = measured_element("main", 740.0, 500.0);
    let mut article = measured_element("article", 700.0, 300.0);
    article.id = Some("runtime-article".into());

    let mut heading = measured_element("h1", 680.0, 36.0);
    heading.children.push(measured_text("Browser projections", 340.0));
    article.children.push(heading);

    let mut paragraph = measured_element("p", 680.0, 64.0);
    paragraph.children.push(measured_text("Text search crosses ", 160.0));
    let mut strong = measured_element("strong", 96.0, 20.0);
    strong.children.push(measured_text("rich runs", 90.0));
    paragraph.children.push(strong);
    paragraph.children.push(measured_text(" and ", 30.0));
    let mut link = measured_element("a", 86.0, 20.0).attr("href", "/docs");
    link.children.push(measured_text("links", 52.0));
    paragraph.children.push(link);
    article.children.push(paragraph);

    let mut image = measured_element("img", 160.0, 100.0)
        .attr("src", "/assets/architecture.png")
        .attr("alt", "Architecture diagram");
    image.id = Some("architecture-image".into());
    article.children.push(image);
    main.children.push(article);
    body.children.push(main);

    let mut form = measured_element("form", 360.0, 180.0)
        .attr("id", "login-form")
        .attr("name", "login")
        .attr("action", "/session")
        .attr("method", "post");

    let mut username = measured_element("input", 340.0, 36.0)
        .attr("id", "username")
        .attr("name", "username")
        .attr("type", "email")
        .attr("placeholder", "Email address")
        .attr("required", "")
        .attr("aria-invalid", "true")
        .attr("data-focused", "true");
    username.attributes.insert("autocomplete".into(), "username".into());

    let mut password = measured_element("input", 340.0, 36.0)
        .attr("id", "password")
        .attr("name", "password")
        .attr("type", "password")
        .attr("placeholder", "Password")
        .attr("required", "");
    password.attributes.insert("autocomplete".into(), "current-password".into());

    let remember = measured_element("input", 24.0, 24.0)
        .attr("id", "remember-me")
        .attr("name", "remember")
        .attr("type", "checkbox")
        .attr("checked", "")
        .attr("disabled", "");
    let mut submit = measured_element("button", 140.0, 40.0)
        .attr("data-action", "login");
    submit.children.push(measured_text("Accedi", 56.0));
    form.children.extend([username, password, remember, submit]);
    body.children.push(form);

    BlinkPageSnapshot {
        root: body,
        stylesheet_index: StylesheetIndex::default(),
    }
}

fn assert_quad_matches(bounds: ui_ai_lang::projections::ProjectionRect, response: &str) {
    let expected = format!(
        "\"content\":[{},{},{},{},{},{},{},{}]",
        bounds.x,
        bounds.y,
        bounds.x + bounds.width,
        bounds.y,
        bounds.x + bounds.width,
        bounds.y + bounds.height,
        bounds.x,
        bounds.y + bounds.height
    );
    assert!(
        response.contains(&expected),
        "DOM.getBoxModel content quad mismatch.\nExpected: {expected}\nResponse: {response}"
    );
}

#[test]
fn at15_native_projection_pipeline_autofill_ax_text_and_cdp() {
    let constraints = Constraints::new(0.0, 800.0, 0.0, 1200.0).expect("constraints");

    // The converter accepts a Blink-produced tree with computed declarations;
    // it does not parse raw HTML or duplicate the Blink CSS cascade.
    let page = convert_html_css(&login_article_snapshot()).expect("Blink snapshot conversion");
    let canonical_sgbin = write_sgbin(&page.resolved).expect("canonical SGBIN write");
    let view = SceneGraphView::parse_zero_copy(&canonical_sgbin).expect("validated SGBIN view");
    let layout = compute_layout(&view, constraints).expect("two-pass canonical layout");
    let scene = HybridScene::new(view);

    let mut runtime =
        RuntimeState::from_converted(page.clone(), constraints).expect("JS runtime");
    let projection = ProjectionSnapshot::from_scene_with_runtime(
        &scene,
        &layout,
        Some(&runtime),
    )
    .expect("native projection snapshot");

    // Every eligible input under the login form becomes an Autofill field.
    let forms = projection.extract_form_data();
    let login = forms.iter().find(|form| form.id == "login-form").expect("login form");
    assert_eq!(login.fields.len(), 3);
    assert_eq!(
        login.fields.iter().map(|field| field.name.as_str()).collect::<Vec<_>>(),
        vec!["username", "password", "remember"]
    );
    assert!(login.fields[..2].iter().all(|field| field.required));
    assert_eq!(login.fields[0].autocomplete_attribute, "username");
    assert_eq!(login.fields[1].autocomplete_attribute, "current-password");

    let duplicate_target = login.fields[0].node_idx;
    assert!(queue_autofill_values(
        &mut runtime,
        &[
            (duplicate_target, "first".to_owned()),
            (duplicate_target, "second".to_owned()),
        ],
    ).is_err());
    assert!(runtime.drain_events().is_empty(),
        "a rejected Autofill batch must not enqueue partial input events");

    let autofill = login.fields.iter().filter_map(|field| {
        let value = match field.name.as_str() {
            "username" => "teacher@example.test",
            "password" => "not-a-real-password",
            "remember" => return None,
            other => panic!("unexpected field: {other}"),
        };
        Some((field.node_idx, value.to_owned()))
    }).collect::<Vec<_>>();
    apply_autofill_values(&mut runtime, &autofill).expect("queue atomic autofill");

    let input_events = runtime.drain_events();
    assert_eq!(input_events.len(), 2);
    assert!(input_events.iter().all(|event| event.event_type == "input"));

    // apply_autofill_values commits the value-only transaction; it must not
    // request layout or require a Blink text shaper callback.
    assert_eq!(
        runtime.dirty_flag(),
        ui_ai_lang::js_bridge::DirtyFlag::CompositorOnly
    );
    for (node_idx, value) in &autofill {
        assert_eq!(runtime.get_value(*node_idx as usize).as_deref(), Some(value.as_str()));
    }

    // AX projection keeps a valid single-root tree and preserves image alt text.
    // Export from the committed effective scene, including the newly
    // autofilled values and any SPA patches, rather than from the base SGBIN.
    let current_projection =
        ProjectionSnapshot::from_runtime(&runtime).expect("updated runtime projection");
    let ax = current_projection.build_ax_tree_update();
    ax.validate().expect("AX tree invariants");
    let ids = ax.nodes.iter().map(|node| node.id).collect::<std::collections::BTreeSet<_>>();
    assert!(ax.nodes.iter().all(|node| node.child_ids.iter().all(|child| ids.contains(child))));
    for expected_role in ["main", "navigation", "article", "heading", "link"] {
        assert!(
            ax.nodes.iter().any(|node| node.role.as_str() == expected_role),
            "missing AX role {expected_role}"
        );
    }
    assert!(ax.nodes.iter().all(|node| node.role.as_str() != "spacer"));
    let image = ax.nodes.iter().find(|node| node.role.as_str() == "image").expect("image role");
    assert_eq!(image.name, "Architecture diagram");
    let button = ax.nodes.iter().find(|node| node.role.as_str() == "button")
        .expect("button role");
    assert_eq!(button.name, "Accedi");
    let checkbox = ax.nodes.iter().find(|node| node.role.as_str() == "checkBox")
        .expect("checkbox role");
    assert!(checkbox.checked, "checked state must come from the SignalTable");
    assert!(checkbox.disabled, "disabled state must be projected into AX");
    assert!(login.fields[2].disabled, "disabled state must be exposed to Autofill");
    let focused = ax.nodes.iter().find(|node| node.name == "username")
        .expect("username AX node");
    assert!(focused.focused);
    assert!(focused.invalid);

    // Ctrl+F-style indexing covers inline rich runs and links as one text flow.
    let matches = current_projection
        .flat_text_index()
        .find_matches("rich runs and links", true);
    assert_eq!(matches.len(), 1);
    assert!(matches[0].node_idxs.len() >= 3);

    // AT-15: CDP geometry is derived from the exact layout boxes (accumulated
    // through the deterministic parent-relative coordinate chain).
    let field_node = login.fields[0].node_idx;
    let bounds = current_projection
        .absolute_bounds_for_node(field_node)
        .expect("projected absolute box");
    let command = format!("{{\"nodeId\":{}}}", field_node + 1);
    let response = current_projection
        .clone()
        .handle_cdp_command("DOM.getBoxModel", &command)
        .expect("CDP box model");
    assert_quad_matches(bounds, &response);
}
