//! Decode evidence without serde_json::Value's last-key-wins behavior.
//! Check decoded names, including escaped spellings, within each object.
use std::fmt;

use serde::de::{Deserialize, Deserializer, Error, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Number, Value};

pub(crate) fn decode(bytes: &[u8]) -> serde_json::Result<Value> {
    serde_json::from_slice::<Unique>(bytes).map(|value| value.0)
}

struct Unique(Value);

impl<'de> Deserialize<'de> for Unique {
    fn deserialize<D: Deserializer<'de>>(input: D) -> Result<Self, D::Error> {
        input.deserialize_any(UniqueVisitor).map(Unique)
    }
}

struct UniqueVisitor;

impl<'de> Visitor<'de> for UniqueVisitor {
    type Value = Value;

    fn expecting(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str("JSON with unique object keys")
    }

    fn visit_unit<E: Error>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_bool<E: Error>(self, value: bool) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_u64<E: Error>(self, value: u64) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_i64<E: Error>(self, value: i64) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_f64<E: Error>(self, value: f64) -> Result<Value, E> {
        Number::from_f64(value)
            .map(Value::Number)
            .ok_or_else(|| E::custom("non-finite number"))
    }

    fn visit_str<E: Error>(self, value: &str) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
        let mut values = Vec::new();
        while let Some(Unique(value)) = seq.next_element()? {
            values.push(value);
        }
        Ok(Value::Array(values))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
        let mut fields = Map::new();
        while let Some(key) = map.next_key::<String>()? {
            if fields.contains_key(&key) {
                return Err(A::Error::custom("duplicate JSON key"));
            }
            fields.insert(key, map.next_value::<Unique>()?.0);
        }
        Ok(Value::Object(fields))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn decode_preserves_types_and_scopes_names_to_one_object() -> serde_json::Result<()> {
        let raw = br#"[null,false,true,0,18446744073709551615,-9223372036854775808,-0.5,"\u0061",{"x":[{"x":2}]},{"x":3}]"#;
        assert_eq!(
            decode(raw)?,
            json!([null,false,true,0,u64::MAX,i64::MIN,-0.5,"a",{"x":[{"x":2}]},{"x":3}])
        );
        for record in [
            r#"{"mode":"off","mode":"off"}"#,
            r#"{"gate":{"review_forward":true,"\u0072eview_forward":false}}"#,
            r#"[{"claims":[{"x":null,"x":0}]}]"#,
        ] {
            assert!(
                decode(record.as_bytes())
                    .is_err_and(|err| err.to_string().contains("duplicate JSON key"))
            );
        }
        for record in [
            "{}{}",
            "1e999",
            "[1,]",
            "NaN",
            &format!("{}{}", "[".repeat(150), "]".repeat(150)),
        ] {
            assert!(decode(record.as_bytes()).is_err());
        }
        Ok(())
    }
}
