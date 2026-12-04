//! How a label is written into the `id` of its wrapper `<g>` and read back. The `id` is the one
//! free-form string that survives conversion, so the renderer, `inspect` and `frame --ids` read
//! labels from the converted tree: `fframes:pin pstack chef Top 34 0.5 0 0`. Names are
//! percent-escaped into one token that is safe in an XML attribute. `number_pins` appends a
//! number to a pinned label's `id`. Ids typed by hand in this form are not supported.
use std::borrow::Cow;
use std::fmt::Write as _;
use std::sync::atomic::{AtomicBool, Ordering};

use super::{Edge, Pinned, Relation};

pub(crate) const PIN: &str = "fframes:pin ";

/// Set once any label is built: until then no frame can hold one, and converting a frame does
/// not look for them.
pub(crate) static LABELS_USED: AtomicBool = AtomicBool::new(false);

fn escape(text: &str) -> Cow<'_, str> {
    if text.chars().all(char::is_alphanumeric) {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if c.is_alphanumeric() {
            out.push(c);
        } else {
            for b in c.encode_utf8(&mut [0; 4]).bytes() {
                let _ = write!(out, "%{b:02X}");
            }
        }
    }
    Cow::Owned(out)
}

fn unescape(text: &str) -> Option<String> {
    if !text.contains('%') {
        return Some(text.to_owned());
    }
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
        }) => {
            format!(
                "{PIN}{name} {} {edge:?} {gap} {along} {dx} {dy}",
                escape(target)
            )
        }
    }
}

/// The name and relation of the label whose wrapper has the `id`.
pub(crate) fn decode(id: &str) -> Option<(String, Relation)> {
    let mut fields = id.strip_prefix("fframes:")?.split(' ');
    let (kind, name) = (fields.next()?, unescape(fields.next()?)?);
    let num = |it: &mut std::str::Split<'_, char>| it.next()?.parse::<f32>().ok();
    let relation = match kind {
        "label" => Relation::Free,
        "about" => Relation::About {
            target: unescape(fields.next()?)?,
            within: num(&mut fields)?,
        },
        "pin" => {
            let target = unescape(fields.next()?)?;
            let edge = match fields.next()? {
                "Top" => Edge::Top,
                "Bottom" => Edge::Bottom,
                "Left" => Edge::Left,
                "Right" => Edge::Right,
                "Center" => Edge::Center,
                _ => return None,
            };
            let pinned = Pinned {
                target,
                edge,
                gap: num(&mut fields)?,
                along: num(&mut fields)?,
                offset: (num(&mut fields)?, num(&mut fields)?),
            };
            let _ = fields.next(); // optional wrapper number appended by `prepare_pins`
            Relation::Pinned(pinned)
        }
        _ => return None,
    };
    fields.next().is_none().then_some((name, relation))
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
