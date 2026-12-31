//! Deltas (SPEC §6): operations on one surface's document,
//! addressed by element id, and the morph that keeps element identity.
//!
//! Fragments are parsed into a separate **scratch** document, never into the
//! live one: html5ever parses a fragment under the document node, and in the
//! live document that would register ids, form owners and image loads for
//! nodes the morph is about to throw away. Only what the morph actually
//! inserts is built in the live document.

use blitz_dom::{
    Attribute, BaseDocument, DocumentMutator, LocalName, NodeData, NodeId, QualName, local_name, ns,
};
use std::collections::HashSet;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeltaError {
    pub code: &'static str,
    pub detail: String,
}

impl DeltaError {
    fn new(code: &'static str, detail: impl Into<String>) -> DeltaError {
        DeltaError {
            code,
            detail: detail.into(),
        }
    }
}

/// Applies one delta. `touch` is called with the document as it was before
/// the change, for every node whose painted area the delta may change, so
/// the caller can repaint only those (see paint.rs). `gone` gets every node
/// the delta drops: Blitz may give its id to a node the delta makes, which
/// is another element (SPEC §6.4: a control's `rev` starts again).
#[allow(clippy::too_many_arguments)]
pub fn apply(
    doc: &mut BaseDocument,
    scratch: &mut BaseDocument,
    op: &str,
    target: Option<&str>,
    key: Option<&str>,
    payload: &str,
    touch: &mut dyn FnMut(&BaseDocument, NodeId),
    gone: &mut Vec<NodeId>,
) -> Result<(), DeltaError> {
    let parent = |doc: &BaseDocument, id: NodeId| doc.get_node(id).and_then(|n| n.parent);
    let find = |doc: &BaseDocument, id: Option<&str>| -> Result<NodeId, DeltaError> {
        let id =
            id.ok_or_else(|| DeltaError::new("EINVAL", format!("op={op} needs t=<element id>")))?;
        doc.get_element_by_id(id)
            .ok_or_else(|| DeltaError::new("ENOTARGET", id.to_string()))
    };
    let attr_name = || -> Result<QualName, DeltaError> {
        let k = key.ok_or_else(|| DeltaError::new("EINVAL", format!("op={op} needs k=<name>")))?;
        Ok(qual(k))
    };
    // The element whose children the fragment becomes decides how it parses
    // (a `<tr>` only parses inside a table).
    let context = |doc: &BaseDocument, t: NodeId, children_of_target: bool| -> String {
        let of = if children_of_target {
            Some(t)
        } else {
            doc.get_node(t).and_then(|n| n.parent)
        };
        of.and_then(|id| doc.get_node(id))
            .and_then(|n| n.element_data())
            .map(|e| {
                // Inside SVG or MathML a fragment is foreign content (SPEC
                // §6.1, Context): a `path` added to a `g` is SVG's.
                let local = e.name.local.to_string();
                if e.name.ns == ns!(svg)
                    && !matches!(local.as_str(), "foreignObject" | "desc" | "title")
                {
                    "svg".into()
                } else if e.name.ns == ns!(mathml)
                    && !matches!(
                        local.as_str(),
                        "mi" | "mo" | "mn" | "ms" | "mtext" | "annotation-xml"
                    )
                {
                    "math".into()
                } else {
                    local
                }
            })
            .unwrap_or_else(|| "body".into())
    };
    match op {
        "morph" | "" => match target {
            Some(_) => {
                let t = find(doc, target)?;
                let frag = parse(scratch, payload, &context(doc, t, false));
                let elements: Vec<NodeId> = frag
                    .iter()
                    .copied()
                    .filter(|&k| is_element(scratch, k))
                    .collect();
                if elements.len() != 1 {
                    touch(doc, t);
                    if let Some(p) = parent(doc, t) {
                        touch(doc, p);
                    }
                }
                let mut m = doc.mutate();
                if elements.len() == 1 {
                    // The morph touches exactly what it changes.
                    morph_node(&mut m, t, scratch, elements[0], touch, gone);
                } else {
                    let built: Vec<NodeId> =
                        frag.iter().map(|&k| build(&mut m, scratch, k)).collect();
                    m.insert_nodes_before(t, &built);
                    drop_node(&mut m, t, gone);
                }
                Ok(())
            }
            None => {
                // No target: match the payload's top-level elements by id.
                let frag = parse(scratch, payload, "body");
                let mut missing = Vec::new();
                let mut m = doc.mutate();
                for k in frag.iter().copied().filter(|&k| is_element(scratch, k)) {
                    let Some(id) = attr(scratch, k, "id") else {
                        missing.push("(element without id)".to_string());
                        continue;
                    };
                    match m.doc.get_element_by_id(&id) {
                        Some(old) => {
                            morph_node(&mut m, old, scratch, k, touch, gone);
                        }
                        None => missing.push(id),
                    }
                }
                drop(m);
                if missing.is_empty() {
                    Ok(())
                } else {
                    Err(DeltaError::new("ENOTARGET", missing.join(",")))
                }
            }
        },
        "inner" => {
            let t = find(doc, target)?;
            let frag = parse(scratch, payload, &context(doc, t, true));
            let mut m = doc.mutate();
            morph_children(&mut m, t, scratch, &frag, touch, gone);
            Ok(())
        }
        "replace" => {
            let t = find(doc, target)?;
            touch(doc, t);
            if let Some(p) = parent(doc, t) {
                touch(doc, p);
            }
            let frag = parse(scratch, payload, &context(doc, t, false));
            let mut m = doc.mutate();
            let built: Vec<NodeId> = frag.iter().map(|&k| build(&mut m, scratch, k)).collect();
            m.insert_nodes_before(t, &built);
            drop_node(&mut m, t, gone);
            Ok(())
        }
        "append" | "prepend" => {
            let t = find(doc, target)?;
            touch(doc, t);
            let frag = parse(scratch, payload, &context(doc, t, true));
            let mut m = doc.mutate();
            // As Turbo: a child with the same id is morphed in place, not duplicated.
            let mut fresh = Vec::new();
            for k in frag {
                let existing = attr(scratch, k, "id")
                    .and_then(|id| m.doc.get_element_by_id(&id))
                    .filter(|&old| m.parent_id(old) == Some(t));
                match existing {
                    Some(old) => {
                        morph_node(&mut m, old, scratch, k, touch, gone);
                    }
                    None => fresh.push(build(&mut m, scratch, k)),
                }
            }
            if op == "append" {
                m.append_children(t, &fresh);
            } else {
                m.prepend_nodes(t, &fresh);
            }
            Ok(())
        }
        "before" | "after" => {
            let t = find(doc, target)?;
            if let Some(p) = parent(doc, t) {
                touch(doc, p);
            }
            let frag = parse(scratch, payload, &context(doc, t, false));
            let mut m = doc.mutate();
            let built: Vec<NodeId> = frag.iter().map(|&k| build(&mut m, scratch, k)).collect();
            if op == "before" {
                m.insert_nodes_before(t, &built);
            } else {
                m.insert_nodes_after(t, &built);
            }
            Ok(())
        }
        "remove" => {
            let t = find(doc, target)?;
            touch(doc, t);
            if let Some(p) = parent(doc, t) {
                touch(doc, p);
            }
            drop_node(&mut doc.mutate(), t, gone);
            Ok(())
        }
        "attr" => {
            let t = find(doc, target)?;
            let name = attr_name()?;
            if keeps_state(doc, t, &name) || is_there(doc, op, t, key, payload) {
                return Ok(());
            }
            touch(doc, t);
            doc.mutate().set_attribute(t, name, payload);
            Ok(())
        }
        "unattr" => {
            let t = find(doc, target)?;
            let name = attr_name()?;
            if keeps_state(doc, t, &name) || is_there(doc, op, t, key, payload) {
                return Ok(());
            }
            touch(doc, t);
            doc.mutate().clear_attribute(t, name);
            Ok(())
        }
        "text" => {
            let t = find(doc, target)?;
            if is_there(doc, op, t, key, payload) {
                return Ok(());
            }
            touch(doc, t);
            let mut m = doc.mutate();
            let kids = m.child_ids(t);
            if kids.len() == 1 && m.doc.get_node(kids[0]).is_some_and(|n| n.is_text_node()) {
                m.set_node_text(kids[0], payload);
            } else {
                for &k in &kids {
                    gone.extend(subtree(m.doc, k));
                }
                m.remove_and_drop_all_children(t);
                let text = m.create_text_node(payload);
                m.append_children(t, &[text]);
            }
            Ok(())
        }
        "var" => {
            let t = find(doc, target)?;
            touch(doc, t);
            let k = key.ok_or_else(|| DeltaError::new("EINVAL", "op=var needs k=<name>"))?;
            let name = if k.starts_with("--") {
                k.to_string()
            } else {
                format!("--{k}")
            };
            doc.mutate().set_style_property(t, &name, payload);
            Ok(())
        }
        other => Err(DeltaError::new("EINVAL", format!("unknown op={other}"))),
    }
}

/// Attributes that Blitz acts on whenever one is set, to the value it has
/// too: it loads what the attribute names again (an image by `src`,
/// `srcset` or `sizes`, from its cache or, after a load that failed, by a
/// new request; a `source`'s `media` and `type` choose its picture's image
/// again; an SVG image's or a link's `href`, a link's `rel`, a frame's
/// `src` or `srcdoc`), and `min` and `max` put a range input back to its
/// value. A program may set one again for just that, so an op that does
/// is carried out, as before there was an op that changes nothing.
const ACTS_WHEN_SET: [&str; 10] = [
    "src", "srcset", "sizes", "media", "type", "href", "rel", "srcdoc", "min", "max",
];

/// Whether `op` on the element `t` would make the document it finds: an
/// attribute set to the value it has, one removed that is not there, a
/// text that is all the element holds already. Such an op changes nothing
/// and touches nothing, and a delta of them asks for no frame
/// ([`changes_nothing`]).
///
/// Not the attributes that are a control's state (SPEC §6.2): in Blitz
/// setting one puts the control back to it, whatever the user made of the
/// control since, so a program that sets the value it set before still
/// changes something. Nor a `textarea`'s text, which is its value. Nor an
/// attribute that Blitz loads for when it is set ([`ACTS_WHEN_SET`]).
fn is_there(doc: &BaseDocument, op: &str, t: NodeId, key: Option<&str>, payload: &str) -> bool {
    let Some(node) = doc.get_node(t) else {
        return false;
    };
    match op {
        "attr" | "unattr" => {
            let Some(name) = key.map(qual) else {
                return false;
            };
            if matches!(&*name.local, "value" | "checked" | "selected")
                || ACTS_WHEN_SET.contains(&&*name.local)
            {
                return false;
            }
            let has = node
                .attrs()
                .and_then(|attrs| attrs.iter().find(|a| a.name == name))
                .map(|a| a.value.as_str());
            if op == "attr" {
                has == Some(payload)
            } else {
                has.is_none()
            }
        }
        "text" => {
            let textarea = node
                .element_data()
                .is_some_and(|e| &*e.name.local == "textarea");
            let [only] = node.children.as_slice() else {
                return false;
            };
            !textarea
                && doc
                    .get_node(*only)
                    .and_then(|k| k.text_data())
                    .is_some_and(|text| text.content == payload)
        }
        _ => false,
    }
}

/// Whether the op changes nothing in `doc`: its target is there, and what
/// it sets is there already ([`is_there`]), or the control it is for keeps
/// its state (SPEC §6.2). An op that fails is not one of them: its error
/// is the delta's to tell.
pub fn changes_nothing(
    doc: &BaseDocument,
    op: &str,
    target: Option<&str>,
    key: Option<&str>,
    payload: &str,
) -> bool {
    let Some(t) = target.and_then(|id| doc.get_element_by_id(id)) else {
        return false;
    };
    match op {
        "attr" | "unattr" => {
            key.is_some_and(|k| keeps_state(doc, t, &qual(k)) || is_there(doc, op, t, key, payload))
        }
        "text" => is_there(doc, op, t, key, payload),
        _ => false,
    }
}

/// Removes and drops `id` and what it holds, each of them in `gone`.
fn drop_node(m: &mut DocumentMutator<'_>, id: NodeId, gone: &mut Vec<NodeId>) {
    m.remove_and_drop_node_with(id, &mut |n| gone.push(n));
}

/// `id` and every node under it.
fn subtree(doc: &BaseDocument, id: NodeId) -> Vec<NodeId> {
    let mut out = Vec::new();
    let mut stack = vec![id];
    while let Some(n) = stack.pop() {
        out.push(n);
        if let Some(node) = doc.get_node(n) {
            stack.extend(node.children.iter().copied());
        }
    }
    out
}

pub fn qual(name: &str) -> QualName {
    QualName::new(None, ns!(), LocalName::from(name))
}

/// Parses `html` into the scratch document as the children of an element
/// named `context`; returns those children.
fn parse(scratch: &mut BaseDocument, html: &str, context: &str) -> Vec<NodeId> {
    let (wrap_open, wrap_close, depth) = match context {
        "table" | "tbody" | "thead" | "tfoot" => ("<table><tbody>", "</tbody></table>", 2),
        "tr" => ("<table><tbody><tr>", "</tr></tbody></table>", 3),
        "svg" => ("<svg>", "</svg>", 1),
        "math" => ("<math>", "</math>", 1),
        "ul" | "ol" | "select" | "datalist" => ("", "", 0),
        _ => ("", "", 0),
    };
    let body = scratch
        .find_body_node()
        .map(|n| n.id)
        .unwrap_or_else(|| scratch.root_element().id);
    {
        let mut m = scratch.mutate();
        if depth == 0 {
            m.set_inner_html(body, html);
        } else {
            m.set_inner_html(body, &format!("{wrap_open}{html}{wrap_close}"));
        }
    }
    let mut parent = body;
    for _ in 0..depth {
        match scratch.get_node(parent).and_then(|n| {
            n.children
                .iter()
                .copied()
                .find(|&c| scratch.get_node(c).is_some_and(|n| n.is_element()))
        }) {
            Some(c) => parent = c,
            None => break,
        }
    }
    scratch
        .get_node(parent)
        .map(|n| n.children.to_vec())
        .unwrap_or_default()
}

/// Builds a detached copy of the scratch subtree at `s` in the live document.
fn build(m: &mut DocumentMutator<'_>, scratch: &BaseDocument, s: NodeId) -> NodeId {
    let Some(node) = scratch.get_node(s) else {
        return m.create_text_node("");
    };
    match &node.data {
        NodeData::Element(el) => {
            let attrs: Vec<Attribute> = el.attrs().to_vec();
            let id = m.create_element(el.name.clone(), attrs);
            let kids: Vec<NodeId> = node
                .children
                .iter()
                .map(|&c| build(m, scratch, c))
                .collect();
            if !kids.is_empty() {
                m.append_children(id, &kids);
            }
            id
        }
        NodeData::Text(t) => m.create_text_node(&t.content),
        NodeData::Comment { contents } => m.create_comment_node(contents),
        _ => m.create_text_node(""),
    }
}

fn is_element(doc: &BaseDocument, id: NodeId) -> bool {
    doc.get_node(id).is_some_and(|n| n.is_element())
}

fn attr(doc: &BaseDocument, id: NodeId, name: &str) -> Option<String> {
    doc.get_node(id)?
        .attrs()?
        .iter()
        .find(|a| &*a.name.local == name)
        .map(|a| a.value.clone())
}

#[derive(PartialEq, Eq)]
enum Shape {
    Element(QualName, Option<String>),
    Text(String),
    Comment,
    Other,
}

fn shape(doc: &BaseDocument, id: NodeId) -> Shape {
    let Some(node) = doc.get_node(id) else {
        return Shape::Other;
    };
    match &node.data {
        NodeData::Element(el) => Shape::Element(
            el.name.clone(),
            el.attr(local_name!("id")).map(str::to_string),
        ),
        NodeData::Text(t) => Shape::Text(t.content.clone()),
        NodeData::Comment { .. } => Shape::Comment,
        _ => Shape::Other,
    }
}

/// Makes `old` (live) look like `new` (scratch), keeping `old`'s identity
/// wherever the two are the same kind of node. Returns the node in its
/// place: `old`, or what replaced it (`old` is then freed).
pub fn morph_node(
    m: &mut DocumentMutator<'_>,
    old: NodeId,
    scratch: &BaseDocument,
    new: NodeId,
    touch: &mut dyn FnMut(&BaseDocument, NodeId),
    gone: &mut Vec<NodeId>,
) -> NodeId {
    match (shape(m.doc, old), shape(scratch, new)) {
        (Shape::Text(a), Shape::Text(b)) => {
            if a != b {
                touch(m.doc, old);
                m.set_node_text(old, &b);
            }
            old
        }
        (Shape::Comment, Shape::Comment) => old,
        (Shape::Element(na, ia), Shape::Element(nb, ib))
            if na == nb && (ia == ib || ia.is_none() || ib.is_none()) =>
        {
            sync_attributes(m, old, scratch, new, touch);
            let kids = scratch
                .get_node(new)
                .map(|n| n.children.to_vec())
                .unwrap_or_default();
            morph_children(m, old, scratch, &kids, touch, gone);
            old
        }
        _ => {
            touch(m.doc, old);
            if let Some(p) = m.doc.get_node(old).and_then(|n| n.parent) {
                touch(m.doc, p);
            }
            let built = build(m, scratch, new);
            m.insert_nodes_before(old, &[built]);
            drop_node(m, old, gone);
            built
        }
    }
}

/// SPEC §6.2: a program's `value` or `checked` sets a control's current
/// state, except while the control is focused: the user is editing it, and
/// keeps what they typed. In Blitz the attribute is the current state, so a
/// focused control keeps the attribute too, whichever op changes it.
fn keeps_state(doc: &BaseDocument, id: NodeId, name: &QualName) -> bool {
    matches!(&*name.local, "value" | "checked") && crate::surface::focused_node(doc) == Some(id)
}

fn sync_attributes(
    m: &mut DocumentMutator<'_>,
    old: NodeId,
    scratch: &BaseDocument,
    new: NodeId,
    touch: &mut dyn FnMut(&BaseDocument, NodeId),
) {
    let collect = |doc: &BaseDocument, id: NodeId| -> Vec<(QualName, String)> {
        doc.get_node(id)
            .and_then(|n| n.attrs())
            .map(|a| {
                a.iter()
                    .map(|a| (a.name.clone(), a.value.clone()))
                    .collect()
            })
            .unwrap_or_default()
    };
    let old_attrs = collect(m.doc, old);
    let new_attrs = collect(scratch, new);
    for (name, value) in &new_attrs {
        if keeps_state(m.doc, old, name) {
            continue;
        }
        if !old_attrs.iter().any(|(n, v)| n == name && v == value) {
            touch(m.doc, old);
            m.set_attribute(old, name.clone(), value);
        }
    }
    for (name, _) in &old_attrs {
        if keeps_state(m.doc, old, name) {
            continue;
        }
        if !new_attrs.iter().any(|(n, _)| n == name) {
            touch(m.doc, old);
            m.clear_attribute(old, name.clone());
        }
    }
}

/// Morphs the children of `old_parent` (live) into `new_kids` (scratch).
pub fn morph_children(
    m: &mut DocumentMutator<'_>,
    old_parent: NodeId,
    scratch: &BaseDocument,
    new_kids: &[NodeId],
    touch: &mut dyn FnMut(&BaseDocument, NodeId),
    gone: &mut Vec<NodeId>,
) {
    let old_kids = m.child_ids(old_parent).to_vec();
    let new_ids: HashSet<String> = new_kids
        .iter()
        .filter_map(|&k| attr(scratch, k, "id"))
        .collect();

    let mut used: HashSet<NodeId> = HashSet::new();
    // Each entry: an old node to keep (morphed) or a new one to build.
    let mut plan: Vec<(Option<NodeId>, NodeId)> = Vec::with_capacity(new_kids.len());
    let mut cursor = 0usize;
    for &nk in new_kids {
        let nk_shape = shape(scratch, nk);
        let matched = match &nk_shape {
            Shape::Element(_, Some(id)) => old_kids.iter().copied().find(|&ok| {
                !used.contains(&ok) && attr(m.doc, ok, "id").as_deref() == Some(id.as_str())
            }),
            _ => {
                // Positional match on the same kind of node, skipping old
                // children whose id the new list still wants.
                let mut found = None;
                for (i, &ok) in old_kids.iter().enumerate().skip(cursor) {
                    if used.contains(&ok) {
                        continue;
                    }
                    let same = match (&shape(m.doc, ok), &nk_shape) {
                        (Shape::Element(_, Some(id)), _) if new_ids.contains(id) => false,
                        (Shape::Element(a, None), Shape::Element(b, None)) => a == b,
                        (Shape::Text(_), Shape::Text(_)) => true,
                        (Shape::Comment, Shape::Comment) => true,
                        _ => false,
                    };
                    if same {
                        found = Some(ok);
                        cursor = i + 1;
                        break;
                    }
                }
                found
            }
        };
        if let Some(ok) = matched {
            used.insert(ok);
        }
        plan.push((matched, nk));
    }
    // The kept children's order: a pure reorder moves nodes without adding
    // or removing any, and still changes what the parent paints.
    let kept_before: Vec<NodeId> = old_kids
        .iter()
        .copied()
        .filter(|ok| used.contains(ok))
        .collect();
    let kept_after: Vec<NodeId> = plan.iter().filter_map(|(keep, _)| *keep).collect();
    let structural = plan.iter().any(|(keep, _)| keep.is_none())
        || old_kids.iter().any(|ok| !used.contains(ok))
        || kept_before != kept_after;
    if structural {
        // Children come, go or change places: the parent's box can reflow.
        touch(m.doc, old_parent);
    }
    for &ok in &old_kids {
        if !used.contains(&ok) {
            drop_node(m, ok, gone);
        }
    }
    // Morph the kept nodes, build the new ones, and put everything in order
    // under `old_parent`, moving (not recreating) the kept ones.
    for (i, (keep, nk)) in plan.into_iter().enumerate() {
        // A kept node of another kind (an id moved to another tag) is
        // replaced, and its replacement is what goes in order.
        let want = match keep {
            Some(ok) => morph_node(m, ok, scratch, nk, touch, gone),
            None => build(m, scratch, nk),
        };
        let current = m.child_ids(old_parent);
        match current.get(i) {
            Some(&have) if have == want => {}
            Some(&have) => m.insert_nodes_before(have, &[want]),
            None => m.append_children(old_parent, &[want]),
        }
    }
}

#[cfg(test)]
mod style_delta_tests {
    use super::*;
    use blitz_dom::DocumentConfig;
    use blitz_html::HtmlDocument;

    #[test]
    fn style_text_deltas_reparse_once_per_resolve() {
        let mut doc = HtmlDocument::from_html(
            "<html><body><style id=s>body { width: 10px }</style></body></html>",
            DocumentConfig::default(),
        );
        doc.resolve(0.0);
        let style = doc.get_element_by_id("s").unwrap();
        let generation = doc.stylesheet_generation();
        let mut scratch = BaseDocument::new(DocumentConfig::default());
        for width in [20, 30, 40] {
            apply(
                &mut doc,
                &mut scratch,
                "text",
                Some("s"),
                None,
                &format!("body {{ width: {width}px }}"),
                &mut |_, _| {},
                &mut Vec::new(),
            )
            .unwrap();
        }
        assert_eq!(doc.stylesheet_generation(), generation);
        doc.resolve(0.0);
        assert_eq!(doc.stylesheet_generation(), generation + 1);
        assert_eq!(doc.stylesheet_rule_count(style, &[]), Some(1));
        assert!(
            doc.stylesheet_rule_info(style, &[0])
                .unwrap()
                .css_text
                .contains("40px")
        );
    }

    #[test]
    fn removed_style_does_not_reappear_at_resolve() {
        let mut doc = HtmlDocument::from_html(
            "<html><body><style id=s>body { width: 10px }</style></body></html>",
            DocumentConfig::default(),
        );
        doc.resolve(0.0);
        let style = doc.get_element_by_id("s").unwrap();
        let mut scratch = BaseDocument::new(DocumentConfig::default());
        apply(
            &mut doc,
            &mut scratch,
            "text",
            Some("s"),
            None,
            "body { width: 20px }",
            &mut |_, _| {},
            &mut Vec::new(),
        )
        .unwrap();
        apply(
            &mut doc,
            &mut scratch,
            "remove",
            Some("s"),
            None,
            "",
            &mut |_, _| {},
            &mut Vec::new(),
        )
        .unwrap();
        doc.resolve(0.0);
        assert!(!doc.node_has_stylesheet(style));
    }

    #[test]
    fn relative_selector_pending_clears_after_hover_resolve() {
        stylo_static_prefs::set_pref!("layout.css.has-selector.enabled", true);
        let mut doc = HtmlDocument::from_html(
            "<style>body{margin:0} #outer{width:80px;height:80px} #outer:has(:hover){background:red} #inner{width:40px;height:40px}</style><div id=outer><div id=inner></div></div>",
            DocumentConfig {
                viewport: Some(blitz_traits::shell::Viewport::new(
                    400,
                    300,
                    1.0,
                    blitz_traits::shell::ColorScheme::Light,
                )),
                ..Default::default()
            },
        );
        doc.resolve(0.0);
        assert!(!doc.relative_selector_invalidation_pending());
        assert!(doc.set_hover_to(10.0, 10.0), "hover did not change");
        assert!(doc.relative_selector_invalidation_pending());
        doc.resolve(0.0);
        assert!(!doc.relative_selector_invalidation_pending());
        doc.set_hover_to(10.0, 10.0);
        assert!(!doc.relative_selector_invalidation_pending());
        doc.resolve(0.0);
        assert!(!doc.relative_selector_invalidation_pending());
    }

    #[test]
    fn relative_selector_pending_clears_after_focus_resolve() {
        stylo_static_prefs::set_pref!("layout.css.has-selector.enabled", true);
        let mut doc = HtmlDocument::from_html(
            "<style>#outer:has(:focus){background:red}</style><div id=outer><input id=field></div>",
            DocumentConfig::default(),
        );
        doc.resolve(0.0);
        let field = doc.get_element_by_id("field").unwrap();
        assert!(doc.set_focus_to(field));
        assert!(doc.relative_selector_invalidation_pending());
        doc.resolve(0.0);
        assert!(!doc.relative_selector_invalidation_pending());
        doc.resolve(0.0);
        assert!(!doc.relative_selector_invalidation_pending());
    }
}

#[cfg(test)]
mod taffy_baseline_tests {
    use blitz_dom::DocumentConfig;
    use blitz_html::HtmlDocument;
    use blitz_traits::shell::{ColorScheme, Viewport};

    #[test]
    fn cleared_sibling_stays_below_float_in_collapsed_first_child() {
        let mut doc = HtmlDocument::from_html(
            "<style>body{margin:0}.parent{width:200px}.child{margin-top:30px}.float{float:left;width:80px;height:50px}.next{clear:left;height:10px}</style><div id=parent class=parent><div id=child class=child><div id=float class=float></div></div><div id=next class=next></div></div>",
            DocumentConfig {
                viewport: Some(Viewport::new(400, 300, 1.0, ColorScheme::Light)),
                ..Default::default()
            },
        );
        doc.resolve(0.0);
        let rect = |id| {
            doc.get_client_bounding_rect(doc.get_element_by_id(id).unwrap())
                .unwrap()
        };
        assert_eq!(rect("next").y, rect("float").y + rect("float").height);
    }

    #[test]
    fn counters_generate_content_and_reversed_list_values() {
        use blitz_dom::node::Marker;
        let mut doc = HtmlDocument::from_html(
            "<style>body{counter-reset:n 3}.item:before{counter-increment:n;content:counter(n) ':'}</style><div id=a class=item>A</div><div id=b class=item>B</div><ol reversed><li id=c>C</li><li id=d>D</li></ol><ol start=0><li id=z>Z</li></ol>",
            DocumentConfig {
                viewport: Some(Viewport::new(400, 300, 1.0, ColorScheme::Light)),
                ..Default::default()
            },
        );
        doc.resolve(0.0);
        let before = |doc: &HtmlDocument, id| {
            let node = doc.get_node(doc.get_element_by_id(id).unwrap()).unwrap();
            doc.get_node(node.before().unwrap()).unwrap().text_content()
        };
        let marker = |doc: &HtmlDocument, id| {
            let node = doc.get_node(doc.get_element_by_id(id).unwrap()).unwrap();
            match &node
                .element_data()
                .unwrap()
                .list_item_data
                .as_ref()
                .unwrap()
                .marker
            {
                Marker::String(text) => text.clone(),
                other => panic!("unexpected marker {other:?}"),
            }
        };
        assert_eq!(before(&doc, "a"), "4:");
        assert_eq!(before(&doc, "b"), "5:");
        assert_eq!(marker(&doc, "c"), "2. ");
        assert_eq!(marker(&doc, "d"), "1. ");
        assert_eq!(marker(&doc, "z"), "0. ");
        let a = doc.get_element_by_id("a").unwrap();
        doc.mutate()
            .set_attribute(a, blitz_dom::qual_name!("class"), "");
        doc.resolve(0.0);
        assert_eq!(before(&doc, "b"), "4:");
    }

    #[test]
    fn ordered_list_values_and_counters_follow_deltas() {
        use blitz_dom::node::Marker;
        let mut doc = HtmlDocument::from_html(
            "<ol start=3><li id=a>one</li><li id=b value=8>two</li><li id=c>three</li></ol>",
            DocumentConfig {
                viewport: Some(Viewport::new(400, 300, 1.0, ColorScheme::Light)),
                ..Default::default()
            },
        );
        doc.resolve(0.0);
        let marker = |doc: &HtmlDocument, id| {
            let node = doc.get_node(doc.get_element_by_id(id).unwrap()).unwrap();
            match &node
                .element_data()
                .unwrap()
                .list_item_data
                .as_ref()
                .unwrap()
                .marker
            {
                Marker::String(text) => text.clone(),
                other => panic!("unexpected marker {other:?}"),
            }
        };
        assert_eq!(marker(&doc, "a"), "3. ");
        assert_eq!(marker(&doc, "b"), "8. ");
        assert_eq!(marker(&doc, "c"), "9. ");
        let b = doc.get_element_by_id("b").unwrap();
        doc.mutate()
            .set_attribute(b, blitz_dom::qual_name!("value"), "4");
        doc.resolve(0.0);
        assert_eq!(marker(&doc, "b"), "4. ");
        assert_eq!(marker(&doc, "c"), "5. ");
    }

    #[test]
    fn webkit_box_layout_and_legacy_line_clamp() {
        let mut doc = HtmlDocument::from_html(
            "<style>body{margin:0;font:20px/20px sans-serif}.clamp{display:-webkit-box;-webkit-box-orient:vertical;-webkit-line-clamp:2;width:100px}.flex{display:-webkit-box;-webkit-box-orient:horizontal}.item{width:30px;height:10px}</style><div id=clamp class=clamp>one<br>two<br>three</div><div id=plain style='display:block;-webkit-line-clamp:1'>one<br>two<br>three</div><div class=flex><div id=a class=item></div><div id=b class=item></div></div><div style='display:-webkit-box;-webkit-box-orient:vertical'><div id=c class=item></div><div id=d class=item></div></div>",
            DocumentConfig {
                viewport: Some(Viewport::new(400, 300, 1.0, ColorScheme::Light)),
                ..Default::default()
            },
        );
        doc.resolve(0.0);
        let rect = |id| {
            doc.get_client_bounding_rect(doc.get_element_by_id(id).unwrap())
                .unwrap()
        };
        assert_eq!(rect("clamp").height, 40.0);
        assert_eq!(rect("a").y, rect("b").y);
        assert_eq!(rect("b").x, rect("a").x + rect("a").width);
        assert_eq!(rect("c").x, rect("d").x);
        assert_eq!(rect("d").y, rect("c").y + rect("c").height);
        assert_eq!(
            rect("plain").height,
            60.0,
            "ordinary blocks do not get the legacy clamp"
        );
        let id = doc.get_element_by_id("clamp").unwrap();
        doc.mutate()
            .set_attribute(id, blitz_dom::qual_name!("style"), "-webkit-line-clamp:1");
        doc.resolve(0.0);
        assert_eq!(doc.get_client_bounding_rect(id).unwrap().height, 20.0);
        doc.mutate()
            .clear_attribute(id, blitz_dom::qual_name!("style"));
        doc.resolve(0.0);
        assert_eq!(doc.get_client_bounding_rect(id).unwrap().height, 40.0);
    }

    #[test]
    fn table_caption_is_not_misplaced_as_an_anonymous_cell() {
        let mut doc = HtmlDocument::from_html(
            "<style>body{margin:0}td{height:20px;width:40px}</style><table id=t1><caption id=cap>Caption</caption><tr><td id=a>A</td></tr></table><table id=t2><tr><td id=b>B</td></tr></table>",
            DocumentConfig {
                viewport: Some(Viewport::new(400, 300, 1.0, ColorScheme::Light)),
                ..Default::default()
            },
        );
        doc.resolve(0.0);
        let rect = |id| {
            doc.get_client_bounding_rect(doc.get_element_by_id(id).unwrap())
                .unwrap()
        };
        // The caption is laid out above the grid, as wide as the table, and
        // the cell is where it would be without it, moved down by the caption.
        assert!(rect("cap").height > 0.0);
        assert_eq!(rect("cap").y, rect("t1").y);
        assert_eq!(rect("cap").width, rect("t1").width);
        assert_eq!(
            rect("a").y - rect("t1").y,
            rect("b").y - rect("t2").y + rect("cap").height
        );
        assert_eq!(rect("a").x - rect("t1").x, rect("b").x - rect("t2").x);
    }

    #[test]
    fn anonymous_table_survives_contents_and_parent_restyle() {
        let mut doc = HtmlDocument::from_html(
            "<style>body{margin:0}.cell{display:table-cell;width:40px;height:20px}.contents{display:contents}</style><div id=parent><div class=contents><div id=a class=cell>A</div> <div id=b class=cell>B</div></div></div>",
            DocumentConfig {
                viewport: Some(Viewport::new(400, 300, 1.0, ColorScheme::Light)),
                ..Default::default()
            },
        );
        doc.resolve(0.0);
        let check = |doc: &HtmlDocument| {
            let rect = |id| {
                doc.get_client_bounding_rect(doc.get_element_by_id(id).unwrap())
                    .unwrap()
            };
            assert_eq!(rect("a").y, rect("b").y);
            assert_eq!(rect("b").x, rect("a").x + rect("a").width);
        };
        check(&doc);
        let parent = doc.get_element_by_id("parent").unwrap();
        doc.mutate()
            .set_attribute(parent, blitz_dom::qual_name!("style"), "color:red");
        doc.resolve(0.0);
        check(&doc);
    }

    #[test]
    fn anonymous_table_fixup_keeps_misparented_cells_and_content() {
        let mut doc = HtmlDocument::from_html(
            "<style>body{margin:0}.cell{display:table-cell;width:40px;height:20px}.table{display:table}.content{display:block;width:60px;height:20px}</style><div><div id=a class=cell>A</div> <div id=b class=cell>B</div></div><div class=table><div id=content class=content>C</div></div>",
            DocumentConfig {
                viewport: Some(Viewport::new(400, 300, 1.0, ColorScheme::Light)),
                ..Default::default()
            },
        );
        doc.resolve(0.0);
        let rect = |id| {
            doc.get_client_bounding_rect(doc.get_element_by_id(id).unwrap())
                .unwrap()
        };
        assert_eq!(rect("a").y, rect("b").y);
        assert_eq!(rect("b").x, rect("a").x + rect("a").width);
        assert_eq!(
            (rect("content").width, rect("content").height),
            (60.0, 20.0)
        );
    }

    #[test]
    fn svg_image_natural_dimensions_use_css_and_viewbox() {
        use blitz_dom::node::SvgImageData;
        let parse = |s: &str| SvgImageData::from_data(s.as_bytes(), &Default::default()).unwrap();
        let square = parse(
            "<svg xmlns='http://www.w3.org/2000/svg' width='100' viewBox='0 0 200 200'><rect width='200' height='200'/></svg>",
        );
        assert_eq!(square.intrinsic_width(), Some(100.0));
        assert_eq!(square.intrinsic_height(), None);
        assert_eq!(
            (square.tree.size().width(), square.tree.size().height()),
            (100.0, 100.0)
        );
        let zero = parse(
            "<svg xmlns='http://www.w3.org/2000/svg' width='0' height='100' viewBox='0 0 100 100'/>",
        );
        assert_eq!(zero.intrinsic_width(), Some(0.0));
        let styled = parse(
            "<svg xmlns='http://www.w3.org/2000/svg' width='10' height='100' style='width:50px' viewBox='0 0 100 100'/>",
        );
        assert_eq!(styled.intrinsic_width(), Some(50.0));
    }

    #[test]
    fn wrapping_inline_flex_counts_padding_in_outer_width() {
        let mut doc = HtmlDocument::from_html(
            "<style>body{margin:0}.outer{width:300px}.flex{display:inline-flex;flex-wrap:wrap;padding:0 20px}.item{width:150px;height:10px;flex:none}</style><div class=outer><div id=flex class=flex><div class=item></div><div class=item></div><div class=item></div></div></div>",
            DocumentConfig {
                viewport: Some(Viewport::new(400, 300, 1.0, ColorScheme::Light)),
                ..Default::default()
            },
        );
        doc.resolve(0.0);
        let rect = doc
            .get_client_bounding_rect(doc.get_element_by_id("flex").unwrap())
            .unwrap();
        assert_eq!(rect.width, 300.0);
        assert_eq!(rect.height, 30.0);
    }

    #[test]
    fn bidi_controls_alone_do_not_make_a_line_box() {
        let mut doc = HtmlDocument::from_html(
            "<style>body{margin:0;font:20px/20px sans-serif}.abs{position:absolute}.box{display:inline-block;width:5px;height:5px}</style><div id=empty><span dir=ltr>&#x2066;&#x2069;</span></div><div id=absolute><span dir=rtl>&#x202a;<i class=abs></i>&#x202c;</span></div><div id=withbox><span dir=ltr><i class=box></i></span></div><div id=withtext><span dir=rtl>x</span></div>",
            DocumentConfig {
                viewport: Some(Viewport::new(400, 300, 1.0, ColorScheme::Light)),
                ..Default::default()
            },
        );
        doc.resolve(0.0);
        let rect = |id| {
            doc.get_client_bounding_rect(doc.get_element_by_id(id).unwrap())
                .unwrap()
        };
        assert_eq!(rect("empty").height, 0.0);
        assert_eq!(rect("absolute").height, 0.0);
        assert!(rect("withbox").height > 0.0);
        assert_eq!(rect("withtext").height, 20.0);
    }

    #[test]
    fn block_replaced_elements_avoid_floats() {
        let mut doc = HtmlDocument::from_html(
            "<style>body{margin:0}.outer{width:200px}.float{float:left;width:120px;height:100px}canvas{display:block;width:80px;height:50px}</style><div class=outer><div class=float></div><canvas id=image width=80 height=50></canvas></div>",
            DocumentConfig {
                viewport: Some(Viewport::new(400, 300, 1.0, ColorScheme::Light)),
                ..Default::default()
            },
        );
        doc.resolve(0.0);
        let image = doc
            .get_client_bounding_rect(doc.get_element_by_id("image").unwrap())
            .unwrap();
        assert_eq!(image.x, 120.0);
        assert_eq!(image.y, 0.0);
    }

    #[test]
    fn authored_replaced_sizes_overflow_and_survive_zero_height_parent() {
        let mut doc = HtmlDocument::from_html(
            "<style>body{margin:0}.outer{width:200px}.ratio{height:0}.ratio svg{width:100%;height:auto}</style><div class=outer><canvas id=canvas width=400 height=300></canvas><div class=ratio><svg id=svg width=400 height=200 viewBox='0 0 400 200'></svg></div></div>",
            DocumentConfig {
                viewport: Some(Viewport::new(800, 600, 1.0, ColorScheme::Light)),
                ..Default::default()
            },
        );
        doc.resolve(0.0);
        let rect = |id| {
            doc.get_client_bounding_rect(doc.get_element_by_id(id).unwrap())
                .unwrap()
        };
        assert_eq!(
            (rect("canvas").width, rect("canvas").height),
            (400.0, 300.0)
        );
        assert_eq!((rect("svg").width, rect("svg").height), (200.0, 100.0));
    }

    #[test]
    fn forced_breaks_and_nowrap_inline_boxes_keep_line_boundaries() {
        let mut doc = HtmlDocument::from_html(
            "<style>body{margin:0;font:20px/20px sans-serif}.abs{position:absolute}.nowrap{width:100px;white-space:nowrap}.box{display:inline-block;width:80px;height:10px}</style><div id=two>text<br><br><span class=abs></span></div><div id=three>text<br><span class=abs></span><br>x</div><div class=nowrap><span id=one class=box></span><span id=other class=box></span></div>",
            DocumentConfig {
                viewport: Some(Viewport::new(400, 300, 1.0, ColorScheme::Light)),
                ..Default::default()
            },
        );
        doc.resolve(0.0);
        let rect = |id| {
            doc.get_client_bounding_rect(doc.get_element_by_id(id).unwrap())
                .unwrap()
        };
        assert_eq!(rect("two").height, 40.0);
        assert_eq!(rect("three").height, 60.0);
        assert_eq!(rect("one").y, rect("other").y);
    }

    #[test]
    fn inline_blocks_use_the_last_baseline_of_nested_block_content() {
        let mut doc = HtmlDocument::from_html(
            "<style>body{margin:0;font:20px/20px sans-serif} span{display:inline-block}</style><div><span id=direct>one<br>two</span><span id=nested><div>one<br>two</div></span></div>",
            DocumentConfig {
                viewport: Some(Viewport::new(400, 300, 1.0, ColorScheme::Light)),
                ..Default::default()
            },
        );
        doc.resolve(0.0);
        let direct = doc
            .get_client_bounding_rect(doc.get_element_by_id("direct").unwrap())
            .unwrap();
        let nested = doc
            .get_client_bounding_rect(doc.get_element_by_id("nested").unwrap())
            .unwrap();
        assert_eq!(direct.y, nested.y);
        assert_eq!(direct.height, nested.height);

        let nested_id = doc.get_element_by_id("nested").unwrap();
        doc.mutate().set_attribute(
            nested_id,
            blitz_dom::qual_name!("style"),
            "position:relative;top:10px",
        );
        doc.resolve(0.0);
        let moved = doc.get_client_bounding_rect(nested_id).unwrap();
        assert_eq!(moved.y - direct.y, 10.0);
    }
}
