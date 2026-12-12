//! Preserve the receipt format when reading UTC timestamps and GitHub job times.
use serde::{Deserialize, Deserializer, de::Error};
use time::{OffsetDateTime, UtcOffset, format_description::well_known::Rfc3339};

pub(crate) fn serialize<S>(stamp: &OffsetDateTime, serializer: S) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    let utc = stamp
        .checked_to_offset(UtcOffset::UTC)
        .ok_or_else(|| serde::ser::Error::custom("timestamp outside UTC range"))?;
    time::serde::rfc3339::serialize(&utc, serializer)
}

fn parse<E: Error>(stamp: &str) -> Result<OffsetDateTime, E> {
    // time's RFC 3339 parser skips any one byte between date and clock.
    // Keep the three separators accepted by the original receipt reader.
    if !matches!(stamp.as_bytes().get(10), Some(b'T' | b't' | b' ')) {
        return Err(E::custom("invalid timestamp separator"));
    }
    OffsetDateTime::parse(stamp, &Rfc3339)
        .map_err(E::custom)?
        .checked_to_offset(UtcOffset::UTC)
        .ok_or_else(|| E::custom("timestamp outside UTC range"))
}

pub(crate) fn deserialize<'de, D: Deserializer<'de>>(input: D) -> Result<OffsetDateTime, D::Error> {
    parse(&String::deserialize(input)?)
}

pub(crate) fn optional<'de, D: Deserializer<'de>>(
    input: D,
) -> Result<Option<OffsetDateTime>, D::Error> {
    let Some(stamp) = Option::<String>::deserialize(input)? else {
        return Ok(None);
    };
    parse(&stamp).map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    #[test]
    fn distinguish_missing_timestamps_from_invalid_evidence() -> anyhow::Result<()> {
        assert_eq!(optional(Value::Null)?, None);
        assert!(deserialize(Value::Null).is_err());
        let stamp = json!("1969-12-31 19:00:00-05:00");
        assert_eq!(optional(stamp.clone())?, Some(OffsetDateTime::UNIX_EPOCH));
        let decoded = deserialize(stamp)?;
        assert_eq!(decoded.offset(), UtcOffset::UTC);
        let local = decoded.to_offset(UtcOffset::from_hms(-5, 0, 0)?);
        assert_eq!(
            serialize(&local, serde_json::value::Serializer)?,
            json!("1970-01-01T00:00:00Z")
        );
        let beyond = OffsetDateTime::parse("9999-12-31T23:59:59-01:00", &Rfc3339)?;
        assert!(serialize(&beyond, serde_json::value::Serializer).is_err());
        for (input, message) in [
            ("1970-01-01X00:00:00Z", "invalid timestamp separator"),
            ("9999-12-31T23:59:59-01:00", "timestamp outside UTC range"),
        ] {
            assert_eq!(
                optional(json!(input)).map_err(|e| e.to_string()),
                Err(message.to_owned())
            );
            assert_eq!(
                deserialize(json!(input)).map_err(|e| e.to_string()),
                Err(message.to_owned())
            );
        }
        Ok(())
    }
}
