//! How a label is written into the `id` of its wrapper `<g>` and read back. The `id` is the one
//! free-form string that survives conversion, so the renderer, `inspect` and `frame --ids` read
//! labels from the converted tree: `fframes:pin pstack chef Top 34 0.5 0 0`. Names are
//! percent-escaped into one token that is safe in an XML attribute. `number_pins` appends a
//! number to a pinned label's `id`. Ids typed by hand in this form are not supported.
use std::fmt::Write as _;
use std::sync::atomic::{AtomicBool, Ordering};

use super::{Edge, Pinned, Relation};

pub(crate) const PIN: &str = "fframes:pin ";
const EDGES: [Edge; 5] = [
    Edge::Top,
    Edge::Bottom,
    Edge::Left,
    Edge::Right,
    Edge::Center,
];

/// Set once any label is built: until then no frame can hold one, and converting a frame does
/// not look for them.
pub(crate) static LABELS_USED: AtomicBool = AtomicBool::new(false);

/// Percent-escapes everything but letters and digits.
fn escape(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        if c.is_alphanumeric() {
            out.push(c);
        } else {
            for byte in c.encode_utf8(&mut [0; 4]).bytes() {
                let _ = write!(out, "%{byte:02X}");
            }
        }
    }
    out
}

fn unescape(text: &str) -> Option<String> {
    let mut parts = text.split('%');
    let mut bytes = parts.next()?.as_bytes().to_vec();
    for part in parts {
        bytes.push(u8::from_str_radix(part.get(..2)?, 16).ok()?);
        bytes.extend_from_slice(&part.as_bytes()[2..]);
    }
    String::from_utf8(bytes).ok()
}

pub(crate) fn encode(name: &str, relation: &Relation) -> String {
    LABELS_USED.store(true, Ordering::Relaxed);
    let name = escape(name);
    match relation {
        Relation::Free => format!("fframes:label {name}"),
        Relation::About { target, within } => {
            format!("fframes:about {name} {} {within}", escape(target))
        }
        Relation::Pinned(Pinned {
            target,
            edge,
            gap,
            along,
            offset: (dx, dy),
        }) => format!(
            "{PIN}{name} {} {edge:?} {gap} {along} {dx} {dy}",
            escape(target)
        ),
    }
}

/// The name and relation of the label whose wrapper has the `id`.
pub(crate) fn decode(id: &str) -> Option<(String, Relation)> {
    let fields: Vec<&str> = id.strip_prefix("fframes:")?.split(' ').collect();
    let text = |i: usize| unescape(fields.get(i)?);
    let number = |i: usize| fields.get(i)?.parse::<f32>().ok();
    let relation = match (fields[0], fields.len()) {
        ("label", 2) => Relation::Free,
        ("about", 4) => Relation::About {
            target: text(2)?,
            within: number(3)?,
        },
        ("pin", 8 | 9) => Relation::Pinned(Pinned {
            target: text(2)?,
            edge: EDGES
                .into_iter()
                .find(|edge| format!("{edge:?}") == fields[3])?,
            gap: number(4)?,
            along: number(5)?,
            offset: (number(6)?, number(7)?),
        }),
        _ => return None,
    };
    Some((text(1)?, relation))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round_trip(name: &str, relation: Relation) {
        let id = encode(name, &relation);
        assert_eq!(decode(&id), Some((name.to_owned(), relation)), "{id}");
    }

    #[test]
    fn labels_round_trip_through_the_id() {
        let pinned = Relation::Pinned(Pinned {
            target: "kitchen/chef wall".into(),
            edge: Edge::Left,
            gap: 34.5,
            along: 0.35,
            offset: (-2., 6.25),
        });
        round_trip("pstack", Relation::Free);
        round_trip("", Relation::Free);
        round_trip("the pill = 50% <of> \"it\" & 'more'", pinned.clone());
        round_trip(
            "command",
            Relation::About {
                target: "rail".into(),
                within: 96.,
            },
        );
        let numbered = format!("{} 12", encode("pill", &pinned));
        assert_eq!(decode(&numbered), Some(("pill".to_owned(), pinned)));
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
            "fframes:label a b",
            "fframes:pin x chef Up 1 0 0 0",
            "fframes:label %zz",
            "fframes:sticker x",
        ] {
            assert_eq!(decode(id), None, "{id}");
        }
    }
}
