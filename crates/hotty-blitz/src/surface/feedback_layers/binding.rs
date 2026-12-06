//! Admission for the canvas feedback binding, from the document's resolved
//! cascade. The painter separately checks where the stacking group can split.

use blitz_dom::{BaseDocument, Node, NodeId};
use cssparser::{ParseError, Parser, Token};
use style::applicable_declarations::CascadePriority;
use style::computed_values::position::T as Position;
use style::custom_properties::{Name, VariableValue};
use style::properties::{
    CSSWideKeyword, ComputedValues, CustomDeclarationValue, LonghandId, PropertyDeclaration,
    PropertyDeclarationId,
};
use style::rule_tree::CascadeOrigin;
use style::shared_lock::{SharedRwLockReadGuard, StylesheetGuards};
use style::stylesheets::{CssRule, StylesheetInDocument};
use style::substitution::{References, SubstitutionArgument, SubstitutionFunction};
use style::values::computed::basic_shape::ClipPath;
use style::values::computed::{Contain, OffsetPath, Overflow, Rotate};
use style::values::generics::ClipRectOrAuto;
use style::values::generics::transform::{Scale, Translate};
use style_traits::ToCss as _;

const TRAVEL: [&str; 2] = ["hotty-translate-x", "hotty-translate-y"];
const INHERITED: [&str; 5] = [
    TRAVEL[0],
    TRAVEL[1],
    "hotty-scale",
    "hotty-origin-x",
    "hotty-origin-y",
];
const RESERVED: [&str; 6] = [
    INHERITED[0],
    INHERITED[1],
    INHERITED[2],
    INHERITED[3],
    INHERITED[4],
    "hotty-rotate",
];

const TRANSLATE: &str = "\
    calc((var(--hotty-origin-x,0) + var(--hotty-translate-x,0) + var(--hotty-scale,1) * (var(--canvas-x) - var(--hotty-origin-x,0))) * 1px) \
    calc((var(--hotty-origin-y,0) + var(--hotty-translate-y,0) + var(--hotty-scale,1) * (var(--canvas-y) - var(--hotty-origin-y,0))) * 1px)";
const SCALE: &str = "calc(var(--canvas-zoom) * var(--hotty-scale,1))";

#[derive(Debug, PartialEq)]
pub(super) struct Binding {
    pub(super) mover: NodeId,
    camera: [f32; 2],
    zoom: f32,
    baked: [f32; 2],
    device_scale: f64,
}

impl Binding {
    pub(super) fn resolve(doc: &BaseDocument, viewport: NodeId) -> Option<Self> {
        let viewport = doc.get_node(viewport)?;
        let primary = viewport.primary_styles()?;
        let fixed_clip = |overflow| matches!(overflow, Overflow::Hidden | Overflow::Clip);
        if doc.has_active_animations()
            || !fixed_clip(primary.get_box().overflow_x)
            || !fixed_clip(primary.get_box().overflow_y)
            || RESERVED.iter().any(|name| {
                let registration = doc.custom_property_registration(&Name::from(*name));
                registration.inherits()
                    || !registration.is_universal()
                    || registration.initial_value.is_some()
            })
        {
            return None;
        }
        let guard = doc.guard().read();
        let guards = StylesheetGuards::same(&guard);
        let viewport_element = viewport.element_data()?;
        let mut travel = [0.0; 2];
        for (i, name) in TRAVEL.into_iter().enumerate() {
            let host = viewport_element.host_property(&format!("--{name}"));
            travel[i] = match (host, custom(&primary, name)) {
                (Some(host), Some(value)) => {
                    let host = number(&host)?;
                    if host != number(&value.css)? {
                        return None;
                    }
                    host
                }
                (None, None) => 0.0,
                _ => return None,
            };
        }
        for (declaration, priority) in declarations(&primary, &guards) {
            if reads_feedback(declaration) {
                return None;
            }
            // The embedder's declarations are important in the inline style
            // layer. Reject any other source that could supply a host value.
            if let PropertyDeclaration::Custom(value) = declaration
                && RESERVED.contains(&value.name.as_ref())
                && !(TRAVEL.contains(&value.name.as_ref())
                    && priority.cascade_level().origin() == CascadeOrigin::Author
                    && priority.cascade_level().is_important()
                    && priority.layer_order().is_style_attribute_layer())
            {
                return None;
            }
        }
        if varies(&primary) || !independent_pseudos(viewport, &guards) {
            return None;
        }
        let device_scale = doc.viewport().scale_f64();
        if device_scale <= 0.0 || !device_scale.is_finite() {
            return None;
        }
        let mut result = None;
        for id in &viewport.children {
            let node = doc.get_node(*id)?;
            let Some(styles) = node.primary_styles() else {
                continue;
            };
            if let Some(binding) = Self::canvas(node, &styles, travel, device_scale, &guards) {
                if result.is_some() {
                    return None;
                }
                result = Some(binding);
            } else if inherits_feedback(&styles, &guards) {
                return None;
            }
        }
        let binding = result?;
        let mover = doc.get_node(binding.mover)?;
        if !independent_pseudos(mover, &guards)
            || mover.children.iter().any(|id| {
                doc.get_node(*id)
                    .and_then(Node::primary_styles)
                    .is_some_and(|style| inherits_feedback(&style, &guards))
            })
            || doc
                .author_stylesheets()
                .chain(doc.user_stylesheets())
                .chain(doc.useragent_stylesheets())
                .any(|sheet| uncertain_rules(sheet.contents(&guard).rules(&guard), &guard))
        {
            return None;
        }
        fixed_hit_path(doc, viewport.id, mover)?;
        Some(binding)
    }

    fn canvas(
        node: &Node,
        style: &ComputedValues,
        travel: [f32; 2],
        device_scale: f64,
        guards: &StylesheetGuards<'_>,
    ) -> Option<Self> {
        let box_style = style.get_box();
        let origin = &box_style.transform_origin;
        if box_style.display.is_none()
            || box_style.display.is_contents()
            || box_style.position != Position::Absolute
            || !style.effective_zoom.is_one()
            || varies(style)
            || !box_style.transform.0.is_empty()
            || !matches!(box_style.rotate, Rotate::None)
            || !matches!(box_style.offset_path, OffsetPath::None)
            || origin.horizontal.to_length()?.px() != 0.0
            || origin.vertical.to_length()?.px() != 0.0
            || origin.depth.px() != 0.0
        {
            return None;
        }
        let mut translate = None;
        let mut scale = None;
        let mut inherits = [None; INHERITED.len()];
        for (declaration, _) in declarations(style, guards) {
            match declaration.id() {
                PropertyDeclarationId::Longhand(LonghandId::Translate) => {
                    translate.get_or_insert_with(|| exact(declaration, TRANSLATE));
                }
                PropertyDeclarationId::Longhand(LonghandId::Scale) => {
                    scale.get_or_insert_with(|| exact(declaration, SCALE));
                }
                PropertyDeclarationId::Custom(name) => {
                    let name: &str = name.as_ref();
                    if let Some(i) = INHERITED.iter().position(|key| *key == name)
                        && let PropertyDeclaration::Custom(value) = declaration
                    {
                        inherits[i].get_or_insert(matches!(
                            value.value,
                            CustomDeclarationValue::CSSWideKeyword(CSSWideKeyword::Inherit)
                        ));
                    }
                    if reads_feedback(declaration) {
                        return None;
                    }
                }
                _ if reads_feedback(declaration) => return None,
                _ => {}
            }
        }
        if translate != Some(true)
            || scale != Some(true)
            || inherits.iter().any(|value| *value != Some(true))
        {
            return None;
        }

        let camera = [
            number(&custom(style, "canvas-x")?.css)?,
            number(&custom(style, "canvas-y")?.css)?,
        ];
        let zoom = number(&custom(style, "canvas-zoom")?.css)?;
        let Translate::Translate(x, y, z) = &box_style.translate else {
            return None;
        };
        let baked = [x.to_length()?.px(), y.to_length()?.px()];
        if zoom <= 0.0
            || box_style.scale != Scale::Scale(zoom, zoom, 1.0)
            || z.px() != 0.0
            || baked != [camera[0] + travel[0], camera[1] + travel[1]]
        {
            return None;
        }
        Some(Self {
            mover: node.id,
            camera,
            zoom,
            baked,
            device_scale,
        })
    }

    /// The absolute host travel, before the CSS writer's whole-device-pixel
    /// rounding. The raster already contains the camera and its initial pan.
    pub(super) fn translation(&self, travel: [f64; 2], device_scale: f64) -> Option<[i64; 2]> {
        if device_scale != self.device_scale {
            return None;
        }
        let mut delta = [0; 2];
        for (i, value) in travel.into_iter().enumerate() {
            let device = (value * device_scale).round();
            // Do the same thousandth-CSS-pixel rounding as the host writer.
            let written = ((device / device_scale * 1000.0).round() / 1000.0) as f32;
            let translated = self.camera[i] + written;
            let by = (f64::from(translated) - f64::from(self.baked[i])) * device_scale;
            let whole = by.round();
            if !by.is_finite() || (by - whole).abs() >= 0.01 || whole.abs() >= i64::MAX as f64 {
                return None;
            }
            delta[i] = whole as i64;
        }
        Some(delta)
    }
}

/// A normal paint child receives the point through its own inverse transform
/// during the ordinary Blitz hit walk. Hoisted children are also gated by
/// an ancestor's cached overflow, which cannot track a compositor pose.
fn fixed_hit_path<'a>(doc: &'a BaseDocument, viewport: NodeId, mut child: &'a Node) -> Option<()> {
    if child.z_index() != 0 || child.containing_block() != Some(viewport) {
        return None;
    }
    let root = doc.try_root_element()?.id;
    while child.id != root {
        let parent = doc.get_node(child.containing_block()?)?;
        if !parent.paint_children.borrow().as_ref()?.contains(&child.id)
            || !plain_fixed_clip(parent)
        {
            return None;
        }
        child = parent;
    }
    Some(())
}

/// The hit walk understands rectangular overflow clips on both axes.
fn plain_fixed_clip(node: &Node) -> bool {
    let Some(style) = node.primary_styles() else {
        return false;
    };
    let offset = node.scroll_offset();
    let box_style = style.get_box();
    if offset.x != 0.0
        || offset.y != 0.0
        || node.transform().is_some()
        || !matches!(style.get_effects().clip, ClipRectOrAuto::Auto)
        || !matches!(style.get_svg().clip_path, ClipPath::None)
        || box_style.slow_clone_contain().contains(Contain::PAINT)
        || node.element_data().is_some_and(|element| {
            element.raster_image_data().is_some()
                || element.sub_doc_data().is_some()
                || element.text_input_data().is_some()
        })
    {
        return false;
    }
    match (box_style.overflow_x, box_style.overflow_y) {
        (Overflow::Visible, Overflow::Visible) => true,
        (Overflow::Hidden | Overflow::Clip, Overflow::Hidden | Overflow::Clip) => {
            let border = style.get_border();
            [
                &border.border_top_left_radius,
                &border.border_top_right_radius,
                &border.border_bottom_left_radius,
                &border.border_bottom_right_radius,
            ]
            .iter()
            .all(|radius| {
                radius.0.width.0.to_length().is_some_and(|v| v.px() == 0.0)
                    && radius.0.height.0.to_length().is_some_and(|v| v.px() == 0.0)
            })
        }
        _ => false,
    }
}

fn varies(style: &ComputedValues) -> bool {
    let ui = style.get_ui();
    ui.specifies_animations() || ui.specifies_transitions()
}

fn custom<'a>(style: &'a ComputedValues, name: &str) -> Option<&'a VariableValue> {
    Some(
        style
            .custom_properties()
            .get_for_cssom(&Name::from(name))?
            .as_universal()?,
    )
}

fn number(css: &str) -> Option<f32> {
    let mut parser = Parser::new(css);
    let value = parser.expect_number().ok()?;
    (parser.is_exhausted() && value.is_finite()).then_some(value)
}

/// Walk the already matched rules in cascade order, using only each
/// rule node's importance. A cascade-control keyword in the top applicable
/// declaration leaves the binding unproved and is declined by the caller.
fn declarations<'a>(
    style: &'a ComputedValues,
    guards: &'a StylesheetGuards<'a>,
) -> impl Iterator<Item = (&'a PropertyDeclaration, CascadePriority)> {
    style
        .rules
        .iter()
        .flat_map(|rules| rules.self_and_ancestors())
        .filter_map(|node| Some((node.style_source()?, node.cascade_priority())))
        .flat_map(move |(source, priority)| {
            let level = priority.cascade_level();
            source
                .read(level.guard(guards))
                .declaration_importance_iter()
                .rev()
                .filter(move |(_, importance)| *importance == level.importance())
                .map(move |(declaration, _)| (declaration, priority))
        })
}

fn inherits_feedback(style: &ComputedValues, guards: &StylesheetGuards<'_>) -> bool {
    // Non-inheriting registrations cut the propagation at every element.
    // Any further explicit declaration could reopen it, including a CSS-wide
    // keyword synthesized through var() or another cascade layer.
    declarations(style, guards).any(|(declaration, _)| {
        matches!(declaration.id(), PropertyDeclarationId::Custom(name)
            if RESERVED.contains(&name.as_ref()))
    })
}

fn independent_pseudos(node: &Node, guards: &StylesheetGuards<'_>) -> bool {
    node.try_stylo_element_data()
        .and_then(|data| data.get())
        .is_none_or(|data| {
            data.styles
                .pseudos
                .as_array()
                .iter()
                .flatten()
                .all(|style| {
                    !inherits_feedback(style, guards)
                        && !declarations(style, guards).any(|(decl, _)| reads_feedback(decl))
                })
        })
}

fn reads_feedback(declaration: &PropertyDeclaration) -> bool {
    let value = match declaration {
        PropertyDeclaration::WithVariables(value) => value.value.variable_value(),
        PropertyDeclaration::Custom(value) => match &value.value {
            CustomDeclarationValue::Unparsed(value) => value,
            _ => return false,
        },
        _ => return false,
    };
    refers_to_feedback(&value.references)
}

fn refers_to_feedback(references: &References) -> bool {
    references.refs.iter().any(|reference| {
        if let SubstitutionFunction::Var(var) = &reference.function {
            match &var.name {
                SubstitutionArgument::Parsed(name) if RESERVED.contains(&name.0.as_ref()) => {
                    return true;
                }
                SubstitutionArgument::Unparsed(_) => return true,
                _ => {}
            }
        }
        let mut found = false;
        reference.function.for_each_unparsed_value(|value| {
            found |= refers_to_feedback(&value.references);
        });
        found
    })
}

fn uncertain_rules(rules: &[CssRule], guard: &SharedRwLockReadGuard<'_>) -> bool {
    rules.iter().any(|rule| {
        let uncertain = match rule {
            // A style query can observe a host value even when its rule is
            // absent from the matched cascade at the current pose.
            CssRule::Container(rule) => {
                let css = rule.conditions.to_css_string();
                observes_feedback(&mut Parser::new(&css))
            }
            // Lazy pseudos may not appear in the resolved style data.
            CssRule::Style(rule) => {
                let rule = rule.read_with(guard);
                rule.selectors
                    .slice()
                    .iter()
                    .any(|s| s.pseudo_element().is_some())
                    && rule
                        .block
                        .read_with(guard)
                        .declarations()
                        .iter()
                        .any(|decl| {
                            reads_feedback(decl)
                                || matches!(decl.id(), PropertyDeclarationId::Custom(name)
                                if RESERVED.contains(&name.as_ref()))
                        })
            }
            _ => false,
        };
        uncertain || uncertain_rules(rule.children(guard), guard)
    })
}

fn observes_feedback(input: &mut Parser<'_>) -> bool {
    while let Ok(token) = input.next().cloned() {
        match token {
            Token::Ident(name) => {
                if name
                    .strip_prefix("--")
                    .is_some_and(|name| RESERVED.contains(&name))
                {
                    return true;
                }
            }
            Token::Function(name)
                if name.eq_ignore_ascii_case("var")
                    || name.eq_ignore_ascii_case("scroll-state") =>
            {
                return true;
            }
            Token::Function(_)
            | Token::ParenthesisBlock
            | Token::SquareBracketBlock
            | Token::CurlyBracketBlock => {
                if input
                    .parse_nested_block(|input| Ok::<_, ParseError<()>>(observes_feedback(input)))
                    .unwrap_or(true)
                {
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}

fn exact(declaration: &PropertyDeclaration, expected: &str) -> bool {
    let PropertyDeclaration::WithVariables(value) = declaration else {
        return false;
    };
    same_tokens(
        &mut Parser::new(&value.value.variable_value().css),
        &mut Parser::new(expected),
    )
}

/// This is the token tree retained by Stylo for values containing var().
/// Compare function arguments and number/unit tokens, with CSS comments,
/// formatting and escaped spelling handled by the tokenizer.
fn same_tokens(left: &mut Parser<'_>, right: &mut Parser<'_>) -> bool {
    while let Ok(expected) = right.next().cloned() {
        let Ok(value) = left.next().cloned() else {
            return false;
        };
        let same = match (&value, &expected) {
            (Token::Function(a), Token::Function(b)) if a.eq_ignore_ascii_case(b) => {
                same_block(left, right)
            }
            (Token::ParenthesisBlock, Token::ParenthesisBlock) => same_block(left, right),
            (Token::Number { value: a, .. }, Token::Number { value: b, .. }) => a == b,
            (
                Token::Dimension {
                    value: a,
                    unit: lhs,
                    ..
                },
                Token::Dimension {
                    value: b,
                    unit: rhs,
                    ..
                },
            ) => a == b && lhs.eq_ignore_ascii_case(rhs),
            (Token::Function(_), _) | (_, Token::Function(_)) => false,
            _ => value == expected,
        };
        if !same {
            return false;
        }
    }
    left.is_exhausted()
}

fn same_block(left: &mut Parser<'_>, right: &mut Parser<'_>) -> bool {
    left.parse_nested_block(|left| {
        right.parse_nested_block(|right| {
            if same_tokens(left, right) {
                Ok(())
            } else {
                Err(ParseError::<()>::unexpected_token())
            }
        })
    })
    .is_ok()
}
