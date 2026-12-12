//! The analyzer repeats large assertion maps on every finding. Retain the
//! fields consumed by the projection and validate every other JSON value as
//! it passes through, including strings inside those maps.

use anyhow::{Context, bail};
use serde::de::{Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Value};
use std::collections::BTreeSet;
use std::fmt;
use std::path::Path;

/// The report and each finding have separate field sets. Nested
/// evidence remains intact inside the fields used by the projection.
struct Fields<const REPORT: bool>(Value);

impl<'de, const REPORT: bool> Deserialize<'de> for Fields<REPORT> {
    fn deserialize<D: Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        de.deserialize_map(Self(Value::Null))
    }
}

impl<'de, const REPORT: bool> Visitor<'de> for Fields<REPORT> {
    type Value = Self;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a ripr report or finding object")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self, A::Error> {
        let mut fields = Map::new();
        while let Some(key) = map.next_key::<String>()? {
            let value = match (REPORT, key.as_str()) {
                (true, "findings") => {
                    let rows: Vec<Fields<false>> = map.next_value()?;
                    Value::Array(rows.into_iter().map(|row| row.0).collect())
                }
                (true, "tool" | "mode" | "schema_version" | "summary")
                | (false, "id" | "classification" | "probe" | "ripr") => map.next_value()?,
                _ => {
                    map.next_value::<Discard>()?;
                    continue;
                }
            };
            fields.insert(key, value);
        }
        Ok(Self(Value::Object(fields)))
    }
}

// IgnoredAny bypasses serde_json's UTF-8, number and nesting checks.
// Consume scalars and containers normally without retaining their values.
struct Discard;

impl<'de> Deserialize<'de> for Discard {
    fn deserialize<D: Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        de.deserialize_any(Self)
    }
}

impl<'de> Visitor<'de> for Discard {
    type Value = Self;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("valid JSON")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self, A::Error> {
        while map.next_entry::<Self, Self>()?.is_some() {}
        Ok(self)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self, A::Error> {
        while seq.next_element::<Self>()?.is_some() {}
        Ok(self)
    }

    fn visit_bool<E>(self, _: bool) -> Result<Self, E> {
        Ok(self)
    }
    fn visit_i64<E>(self, _: i64) -> Result<Self, E> {
        Ok(self)
    }
    fn visit_u64<E>(self, _: u64) -> Result<Self, E> {
        Ok(self)
    }
    fn visit_f64<E>(self, _: f64) -> Result<Self, E> {
        Ok(self)
    }
    fn visit_str<E>(self, _: &str) -> Result<Self, E> {
        Ok(self)
    }
    fn visit_unit<E>(self) -> Result<Self, E> {
        Ok(self)
    }
}

pub(super) fn read_projection_fields(reader: impl std::io::Read) -> serde_json::Result<Value> {
    let report: Fields<true> = serde_json::from_reader(reader)?;
    Ok(report.0)
}

pub(super) fn read_report(path: &Path) -> anyhow::Result<Value> {
    let file = std::fs::File::open(path).context("open raw ripr detail")?;
    let reader = std::io::BufReader::with_capacity(128 * 1024, file);
    read_projection_fields(reader).context("parse ripr --format json output")
}

/// Gap classes the detail artifact records: the classifications the
/// `[tools.ripr.gate]` threshold counts as exposure gaps.
const RIPR_GAP_CLASSIFICATIONS: &[&str] =
    &["weakly_exposed", "reachable_unrevealed", "no_static_path"];

/// Validate all findings before either consumer counts canonical gaps.
/// The badge alone reports the suppressed/unsuppressed partition.
pub(super) struct GapSet<'a> {
    pub(super) raw_count: usize,
    pub(super) gaps: Vec<&'a Value>,
}

pub(super) fn validated_gaps(value: &Value) -> anyhow::Result<GapSet<'_>> {
    if value.get("schema_version").and_then(Value::as_str) != Some("0.2")
        || value.get("tool").and_then(Value::as_str) != Some("ripr")
        || value.get("mode").and_then(Value::as_str) != Some("ready")
    {
        bail!("ripr detail envelope is incompatible with pinned ripr 0.10.0");
    }
    let findings = value
        .get("findings")
        .and_then(Value::as_array)
        .context("ripr detail omitted findings array")?;
    let summary_count = value
        .get("summary")
        .and_then(|summary| summary.get("findings"))
        .and_then(Value::as_u64)
        .context("ripr detail omitted summary.findings")?;
    if summary_count != findings.len() as u64 {
        bail!(
            "ripr detail summary.findings={summary_count} does not match findings length {}",
            findings.len()
        );
    }
    let mut gaps = Vec::new();
    let mut finding_ids = BTreeSet::new();
    for (index, finding) in findings.iter().enumerate() {
        let object = finding
            .as_object()
            .with_context(|| format!("ripr finding[{index}] must be an object"))?;
        let id = object
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| !id.trim().is_empty())
            .with_context(|| format!("ripr finding[{index}] omitted id"))?;
        if !finding_ids.insert(id) {
            bail!("ripr detail contains duplicate finding id `{id}`");
        }
        let classification = object
            .get("classification")
            .and_then(Value::as_str)
            .with_context(|| format!("ripr finding `{id}` omitted classification"))?;
        // Validate the pinned vocabulary before filtering: an unfamiliar
        // class cannot establish a complete zero-gap projection. Known
        // uncertainty classes remain non-gaps under the existing policy.
        if RIPR_GAP_CLASSIFICATIONS.contains(&classification) {
            gaps.push(finding);
        } else if !matches!(
            classification,
            "exposed" | "infection_unknown" | "propagation_unknown" | "static_unknown"
        ) {
            bail!("ripr finding `{id}` has unsupported classification {classification:?}");
        }
        let probe = object
            .get("probe")
            .and_then(Value::as_object)
            .with_context(|| format!("ripr finding `{id}` omitted probe object"))?;
        probe
            .get("file")
            .and_then(Value::as_str)
            .filter(|path| !path.trim().is_empty())
            .with_context(|| format!("ripr finding `{id}` omitted probe.file"))?;
        probe
            .get("line")
            .and_then(Value::as_u64)
            .filter(|line| *line > 0)
            .with_context(|| format!("ripr finding `{id}` has invalid probe.line"))?;
    }
    Ok(GapSet {
        raw_count: findings.len(),
        gaps,
    })
}
