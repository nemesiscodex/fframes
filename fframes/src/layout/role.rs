//! How a label or a keep-clear zone is written into its wrapper `<g>` and read back.
//!
//! The role goes into the wrapper's `id`, the one free-form string that survives conversion,
//! so the renderer, `inspect` and `frame --ids` read it from the converted tree:
//! `<g id="fframes:label n=pstack pin=chef edge=top gap=34 along=0.5 dx=0 dy=0">`.
//! Nothing else knows this format; ids typed by hand in this form are not supported.
use std::fmt::Write as _;
use std::sync::atomic::{AtomicBool, Ordering};

use super::{Edge, Pinned, Relation};
use crate::Svgr;

const PREFIX: &str = "fframes:";

/// Set once any label or zone is built: until then no frame can hold one, and converting a
/// frame does not look for them.
static ROLES_USED: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Role {
    Label { name: String, relation: Relation },
    Zone { name: String },
}

pub(crate) fn roles_possible() -> bool {
    ROLES_USED.load(Ordering::Relaxed)
}

pub(crate) fn wrap<'a>(role: &Role, content: Svgr<'a>) -> Svgr<'a> {
    ROLES_USED.store(true, Ordering::Relaxed);
    let id = encode(role);
    crate::svgr!(<g id={id}>{content}</g>)
}

/// Whether the id is a label that has to be moved, without decoding it.
pub(crate) fn is_pinned_label(id: &str) -> bool {
    id.starts_with("fframes:label ") && id.contains(" pin=")
}

/// The id with the label's place among the pinned labels of its frame, which [`decode`]
/// ignores.
pub(crate) fn numbered(id: &str, number: usize) -> String {
    format!("{id} k={number}")
}

fn edge_name(edge: Edge) -> &'static str {
    match edge {
        Edge::Top => "top",
        Edge::Bottom => "bottom",
        Edge::Left => "left",
        Edge::Right => "right",
        Edge::Center => "center",
    }
}

fn parse_edge(name: &str) -> Option<Edge> {
    Some(match name {
        "top" => Edge::Top,
        "bottom" => Edge::Bottom,
        "left" => Edge::Left,
        "right" => Edge::Right,
        "center" => Edge::Center,
        _ => return None,
    })
}

/// Percent-escapes what would end a token or break the attribute in the string build.
fn escape(name: &str, out: &mut String) {
    for c in name.chars() {
        if matches!(c, '%' | '=' | '"' | '\'' | '<' | '>' | '&')
            || c.is_whitespace()
            || c.is_control()
        {
            let mut bytes = [0; 4];
            for byte in c.encode_utf8(&mut bytes).bytes() {
                let _ = write!(out, "%{byte:02X}");
            }
        } else {
            out.push(c);
        }
    }
}

fn unescape(value: &str) -> Option<String> {
    let mut bytes = Vec::with_capacity(value.len());
    let mut rest = value.as_bytes();
    while let Some((&byte, tail)) = rest.split_first() {
        if byte == b'%' {
            let hex = std::str::from_utf8(tail.get(..2)?).ok()?;
            bytes.push(u8::from_str_radix(hex, 16).ok()?);
            rest = &tail[2..];
        } else {
            bytes.push(byte);
            rest = tail;
        }
    }
    String::from_utf8(bytes).ok()
}

pub(crate) fn encode(role: &Role) -> String {
    let mut id = String::from(PREFIX);
    let (kind, name) = match role {
        Role::Label { name, .. } => ("label", name),
        Role::Zone { name } => ("zone", name),
    };
    id.push_str(kind);
    id.push_str(" n=");
    escape(name, &mut id);
    match role {
        Role::Label {
            relation: Relation::Pinned(pinned),
            ..
        } => {
            id.push_str(" pin=");
            escape(&pinned.target, &mut id);
            let _ = write!(
                id,
                " edge={} gap={} along={} dx={} dy={}",
                edge_name(pinned.edge),
                pinned.gap,
                pinned.along,
                pinned.offset.0,
                pinned.offset.1
            );
        }
        Role::Label {
            relation: Relation::About { target, within },
            ..
        } => {
            id.push_str(" about=");
            escape(target, &mut id);
            let _ = write!(id, " within={within}");
        }
        Role::Label {
            relation: Relation::Free,
            ..
        }
        | Role::Zone { .. } => {}
    }
    id
}

pub(crate) fn decode(id: &str) -> Option<Role> {
    let mut tokens = id.strip_prefix(PREFIX)?.split(' ');
    let kind = tokens.next()?;
    let mut fields = std::collections::HashMap::new();
    for token in tokens {
        let (key, value) = token.split_once('=')?;
        fields.insert(key, value);
    }
    let text = |key: &str| fields.get(key).and_then(|value| unescape(value));
    let number = |key: &str| fields.get(key)?.parse::<f32>().ok();
    let name = text("n")?;

    match kind {
        "zone" => Some(Role::Zone { name }),
        "label" => {
            let relation = if let Some(target) = text("pin") {
                Relation::Pinned(Pinned {
                    target,
                    edge: parse_edge(fields.get("edge")?)?,
                    gap: number("gap")?,
                    along: number("along")?,
                    offset: (number("dx")?, number("dy")?),
                })
            } else if let Some(target) = text("about") {
                Relation::About {
                    target,
                    within: number("within")?,
                }
            } else {
                Relation::Free
            };
            Some(Role::Label { name, relation })
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round_trip(role: Role) {
        let id = encode(&role);
        assert_eq!(decode(&numbered(&id, 12)), Some(role.clone()), "{id}");
        assert_eq!(decode(&id), Some(role), "{id}");
    }

    #[test]
    fn roles_round_trip_through_the_id() {
        round_trip(Role::Label {
            name: "pstack".into(),
            relation: Relation::Free,
        });
        round_trip(Role::Label {
            name: "the pill = 50% <of> \"it\" & 'more'".into(),
            relation: Relation::Pinned(Pinned {
                target: "kitchen/chef wall".into(),
                edge: Edge::Left,
                gap: 34.5,
                along: 0.35,
                offset: (-2., 6.25),
            }),
        });
        round_trip(Role::Label {
            name: "command".into(),
            relation: Relation::About {
                target: "rail".into(),
                within: 96.,
            },
        });
        round_trip(Role::Zone {
            name: "webcam".into(),
        });
    }

    #[test]
    fn escaped_ids_are_one_xml_attribute() {
        let id = encode(&Role::Zone {
            name: "a \"b\" <c> & d".into(),
        });
        assert!(!id.contains(['"', '<', '>', '&']), "{id}");
        assert_eq!(id.split(' ').count(), 2, "{id}");
    }

    #[test]
    fn other_ids_are_not_roles() {
        for id in [
            "chef",
            "fframes:",
            "fframes:label",
            "fframes:label pin=chef",
            "fframes:label n=x pin=chef edge=up gap=1 along=0 dx=0 dy=0",
            "fframes:label n=%zz",
            "fframes:sticker n=x",
        ] {
            assert_eq!(decode(id), None, "{id}");
        }
    }
}
