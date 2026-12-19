//! Human-readable rendering of UNION blobs, as `{ type: <variant>,
//! <field>: <value>, … }` (not JSON — no quoting).
//!
//! Delegates to [`crate::turso::union::wire`] for the wire-format decode so this
//! module stays agnostic of SQLite's record format and can't drift from
//! the writer side.

use crate::turso::union::{UnionSchema, wire};

/// Render a UNION blob against `T`'s layout, or `None` if the bytes do
/// not decode as one.
///
/// `None` rather than an error because the only callers are diagnostic —
/// a CLI column renderer and test output — and a half-rendered row is
/// more use to them than a failure.
pub fn render_blob<T: UnionSchema>(blob: &[u8]) -> Option<String> {
    let (tag_index, outer) = wire::decode_union(blob).ok()?;
    let tag = *T::variants().get(tag_index as usize)?;
    let fields = *T::variant_fields().get(tag_index as usize)?;
    let turso::Value::Blob(inner) = outer else {
        return None;
    };
    let values = wire::decode_record(&inner).ok()?;
    render_fields(tag, fields, &values)
}

/// The rendering of one struct variant: `fields` as the type declares them
/// now, `values` as the record holds them.
///
/// The two need not be the same length. `ALTER TYPE … ADD FIELD` changes
/// the declaration and no row, so a record written before it has fewer
/// values than the type has fields; the engine reads the missing ones as
/// NULL and they are rendered as `null`. A record with *more* values than
/// the type declares is not this layout, and is not rendered.
///
/// A field with the empty name is the position of a dropped field
/// (`#[union(dropped)]`). It has no name to print and whatever an old row
/// still holds there is no longer a value of the type, so it is left out.
fn render_fields(tag: &str, fields: &[&str], values: &[turso::Value]) -> Option<String> {
    if values.len() > fields.len() {
        return None;
    }
    let mut out = format!("{{ type: {tag}");
    for (position, field) in fields.iter().enumerate() {
        if field.is_empty() {
            continue;
        }
        let value = values.get(position).unwrap_or(&turso::Value::Null);
        out.push_str(&format!(", {field}: {}", render_value(value)));
    }
    out.push_str(" }");
    Some(out)
}

fn render_value(v: &turso::Value) -> String {
    match v {
        turso::Value::Null => "null".into(),
        turso::Value::Integer(n) => n.to_string(),
        turso::Value::Real(f) => f.to_string(),
        turso::Value::Text(s) => s.clone(),
        turso::Value::Blob(b) => format!("<blob {} bytes>", b.len()),
    }
}

#[cfg(test)]
mod tests {
    use super::render_fields;
    use turso::Value;

    #[test]
    fn a_record_as_long_as_the_type_renders_every_field() {
        assert_eq!(
            render_fields(
                "tg",
                &["a", "b"],
                &[Value::Integer(1), Value::Text("x".into())]
            ),
            Some("{ type: tg, a: 1, b: x }".into())
        );
    }

    #[test]
    fn a_record_from_before_a_field_was_added_renders_the_field_as_null() {
        assert_eq!(
            render_fields("tg", &["a", "b", "c"], &[Value::Integer(1)]),
            Some("{ type: tg, a: 1, b: null, c: null }".into())
        );
    }

    #[test]
    fn the_position_of_a_dropped_field_is_left_out() {
        // An old row still holds a value there, a new row holds NULL, and a
        // row from before the field after it was added holds nothing.
        let fields = ["a", "", "c"];
        for values in [
            vec![
                Value::Integer(1),
                Value::Text("old".into()),
                Value::Integer(3),
            ],
            vec![Value::Integer(1), Value::Null, Value::Integer(3)],
        ] {
            assert_eq!(
                render_fields("tg", &fields, &values),
                Some("{ type: tg, a: 1, c: 3 }".into())
            );
        }
        assert_eq!(
            render_fields(
                "tg",
                &fields,
                &[Value::Integer(1), Value::Text("old".into())]
            ),
            Some("{ type: tg, a: 1, c: null }".into())
        );
        assert_eq!(
            render_fields(
                "tg",
                &["", "b"],
                &[Value::Text("old".into()), Value::Integer(2)]
            ),
            Some("{ type: tg, b: 2 }".into())
        );
    }

    #[test]
    fn a_record_longer_than_the_type_is_not_rendered() {
        assert_eq!(
            render_fields("tg", &["a"], &[Value::Integer(1), Value::Integer(2)]),
            None
        );
    }
}
