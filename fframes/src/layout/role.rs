//! How a label is written into its wrapper `<g>` and read back.
//!
//! The label goes into the wrapper's `id`, the one free-form string that survives conversion,
//! so the renderer, `inspect` and `frame --ids` read it from the converted tree:
//! `<g id="fframes:label n=pstack pin=chef edge=top gap=34 along=0.5 dx=0 dy=0">`.
//! Nothing else knows this format; ids typed by hand in this form are not supported.
use std::fmt::Write as _;
use std::sync::atomic::{AtomicBool, Ordering};

use super::{Edge, Pinned, Relation};
use crate::Svgr;

const PREFIX: &str = "fframes:label ";

/// Set once any label is built: until then no frame can hold one, and converting a frame does
/// not look for them.
static LABELS_USED: AtomicBool = AtomicBool::new(false);

pub(crate) fn labels_possible() -> bool {
    LABELS_USED.load(Ordering::Relaxed)
}

pub(crate) fn wrap<'a>(name: &str, relation: &Relation, content: Svgr<'a>) -> Svgr<'a> {
    LABELS_USED.store(true, Ordering::Relaxed);
    let id = encode(name, relation);
    crate::svgr!(<g id={id}>{content}</g>)
}

/// Whether the id is a label that has to be moved, without decoding it.
pub(crate) fn is_pinned_label(id: &str) -> bool {
    id.starts_with(PREFIX) && id.contains(" pin=")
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

pub(crate) fn encode(name: &str, relation: &Relation) -> String {
    let mut id = format!("{PREFIX}n=");
    escape(name, &mut id);
    match relation {
        Relation::Pinned(pinned) => {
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
        Relation::About { target, within } => {
            id.push_str(" about=");
            escape(target, &mut id);
            let _ = write!(id, " within={within}");
        }
        Relation::Free => {}
    }
    id
}

/// The name and relation of the label whose wrapper has the `id`.
pub(crate) fn decode(id: &str) -> Option<(String, Relation)> {
    let fields: std::collections::HashMap<&str, &str> = id
        .strip_prefix(PREFIX)?
        .split(' ')
        .map(|token| token.split_once('='))
        .collect::<Option<_>>()?;
    let text = |key: &str| fields.get(key).and_then(|value| unescape(value));
    let number = |key: &str| fields.get(key)?.parse::<f32>().ok();
    let name = text("n")?;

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
    Some((name, relation))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round_trip(name: &str, relation: Relation) {
        let id = encode(name, &relation);
        let expected = Some((name.to_owned(), relation));
        assert_eq!(decode(&numbered(&id, 12)), expected, "{id}");
        assert_eq!(decode(&id), expected, "{id}");
    }

    #[test]
    fn labels_round_trip_through_the_id() {
        round_trip("pstack", Relation::Free);
        round_trip(
            "the pill = 50% <of> \"it\" & 'more'",
            Relation::Pinned(Pinned {
                target: "kitchen/chef wall".into(),
                edge: Edge::Left,
                gap: 34.5,
                along: 0.35,
                offset: (-2., 6.25),
            }),
        );
        round_trip(
            "command",
            Relation::About {
                target: "rail".into(),
                within: 96.,
            },
        );
    }

    #[test]
    fn escaped_ids_are_one_xml_attribute() {
        let id = encode("a \"b\" <c> & d", &Relation::Free);
        assert!(!id.contains(['"', '<', '>', '&']), "{id}");
        assert_eq!(id.split(' ').count(), 2, "{id}");
    }

    #[test]
    fn other_ids_are_not_labels() {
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
