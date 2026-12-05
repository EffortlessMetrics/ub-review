//! Test-only shadow slice: route-to-lease ownership and inventory.
//! A valid revision/ledger is a prerequisite; comparisons do not authorize work.
//! Out of scope: proof-result routing, raw grant ambiguity and reservation sums.

use std::collections::{BTreeMap, BTreeSet, btree_map::Entry};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::{MAX_TASKS, PacketError, PacketInput, decode};

#[cfg(test)]
use super::{PacketKind, verified_current_tasks_from};
#[cfg(test)]
use std::path::Path;

const ROUTES: &str = "review/receipt_routes.json";
const LEASES: &str = "review/resource_leases.json";
const ROUTE_SCHEMA: &str = "ub-review.receipt_routes.v1";
const MAX_ISSUES: usize = 256;

type Object = Map<String, Value>;
type Index<'a> = BTreeMap<&'a str, &'a Object>;

/// Local observations only. Final label normalization and the whole report's
/// shared issue budget remain outside this separately testable slice.
#[derive(Default, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(super) struct InventoryObservations {
    pub(super) input_unavailable: bool,
    pub(super) overflow: bool,
    pub(super) issues: BTreeSet<(String, String, String)>,
}

impl InventoryObservations {
    fn issue(&mut self, code: &str, path: &str, identity: &str) {
        let next = (code.to_owned(), path.to_owned(), identity.to_owned());
        if self.issues.contains(&next) {
            return;
        }
        if self.issues.len() == MAX_ISSUES {
            self.overflow = true;
        } else {
            self.issues.insert(next);
        }
    }

    fn invalid(&mut self, code: &str, path: &str, identity: &str) {
        self.input_unavailable = true;
        self.issue(code, path, identity);
    }
}

fn usable_id(value: Option<&Value>) -> Option<&str> {
    value?.as_str().filter(|id| {
        !id.trim_matches(|ch: char| ch.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&ch))
            .is_empty()
    })
}

fn detail(value: Option<&Value>) -> &str {
    match value {
        None => "",
        Some(value) => value.as_str().unwrap_or("invalid-identity"),
    }
}

fn rows<'a>(
    value: Option<&'a Value>,
    path: &str,
    key: &str,
    observations: &mut InventoryObservations,
) -> Vec<&'a Object> {
    if let Some(Value::Array(rows)) = value
        && rows.len() <= MAX_TASKS
        && let Some(objects) = rows
            .iter()
            .map(Value::as_object)
            .collect::<Option<Vec<_>>>()
    {
        return objects;
    }
    observations.invalid("invalid_projection_rows", path, key);
    Vec::new()
}

fn index<'a>(
    rows: &[&'a Object],
    path: &str,
    observations: &mut InventoryObservations,
) -> Index<'a> {
    let mut index = Index::new();
    for row in rows {
        let Some(id) = usable_id(row.get("id")) else {
            observations.issue("invalid_identity", path, "");
            continue;
        };
        match index.entry(id) {
            Entry::Vacant(slot) => {
                slot.insert(row);
            }
            Entry::Occupied(_) => observations.issue("duplicate_identity", path, id),
        }
    }
    index
}

fn strings<'a>(route: &'a Object, observations: &mut InventoryObservations) -> Vec<&'a str> {
    if let Some(Value::Array(leases)) = route.get("lease_ids")
        && leases.len() <= MAX_TASKS
        && let Some(ids) = leases.iter().map(Value::as_str).collect::<Option<Vec<_>>>()
    {
        return ids;
    }
    observations.invalid("invalid_projection_rows", ROUTES, "lease_ids");
    Vec::new()
}

fn observe(routes: &Value, leases: &Value, revision: Option<&Value>) -> InventoryObservations {
    let mut observations = InventoryObservations::default();
    let leases = rows(Some(leases), LEASES, "rows", &mut observations);
    let by_id = index(&leases, LEASES, &mut observations);
    if let Some(revision) = revision {
        for lease in &leases {
            if lease.get("revision") != Some(revision) {
                observations.issue("revision_mismatch", LEASES, detail(lease.get("id")));
            }
        }
        if routes.get("revision") != Some(revision) {
            observations.issue("revision_mismatch", ROUTES, detail(routes.get("id")));
        }
    }
    let routes = rows(routes.get("routes"), ROUTES, "routes", &mut observations);
    // Route identity is checked before route contents, as in the current reporter.
    drop(index(&routes, ROUTES, &mut observations));

    // Index only first-by-id lease rows. A duplicate row cannot redirect an
    // existing ID, whereas a distinct refused lease remains in the inventory.
    let mut by_consumer: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for (id, lease) in &by_id {
        if let Some(consumer) = lease.get("consumer").and_then(Value::as_str) {
            by_consumer.entry(consumer).or_default().insert(id);
        }
    }
    let no_leases = BTreeSet::new();
    let mut routed = BTreeSet::new();
    for route in routes {
        let Some(receipt) = usable_id(route.get("receipt_id")) else {
            observations.invalid("invalid_identity", ROUTES, detail(route.get("id")));
            continue;
        };
        if !routed.insert(receipt) {
            observations.issue("duplicate_receipt_route", ROUTES, receipt);
        }
        let ids = strings(route, &mut observations);
        let listed = ids.iter().copied().collect::<BTreeSet<_>>();
        let expected = by_consumer.get(receipt).unwrap_or(&no_leases);
        if ids.len() != listed.len() || &listed != expected {
            observations.issue("route_lease_inventory_mismatch", ROUTES, receipt);
        }
        for id in ids {
            if by_id
                .get(id)
                .and_then(|lease| lease.get("consumer"))
                .and_then(Value::as_str)
                != Some(receipt)
            {
                observations.issue("route_lease_mismatch", ROUTES, detail(route.get("id")));
            }
        }
    }
    observations
}

#[cfg(test)]
fn inspect(root: &Path) -> Result<InventoryObservations, PacketError> {
    let mut input = PacketInput::new(root).map_err(|_| PacketError::Root)?;
    // Bind revision and canonical event/snapshot before inspecting projections.
    let (revision, _) = verified_current_tasks_from(&mut input, PacketKind::Review)?;
    inspect_from(&mut input, &revision)
}

pub(super) fn inspect_from(
    input: &mut PacketInput,
    revision: &crate::RevisionRef,
) -> Result<InventoryObservations, PacketError> {
    let revision = serde_json::to_value(revision).map_err(|_| PacketError::InvalidAdmission)?;
    let leases: Value = decode(input, LEASES)?;
    let routes: Value = decode(input, ROUTES)?;
    if !leases.is_array() {
        return Err(PacketError::InvalidProjection(LEASES));
    }
    if routes.get("schema").and_then(Value::as_str) != Some(ROUTE_SCHEMA) {
        return Err(PacketError::InvalidProjection(ROUTES));
    }
    Ok(observe(&routes, &leases, Some(&revision)))
}

#[test]
#[ignore = "requires independently prepared UB_ROUTE_PROJECTION_CASES corpus"]
fn generated_python_report_matches_route_lease_shadow_slice() -> anyhow::Result<()> {
    let manifest = std::path::PathBuf::from(std::env::var("UB_ROUTE_PROJECTION_CASES")?);
    let root = manifest
        .parent()
        .ok_or_else(|| anyhow::anyhow!("missing corpus parent"))?;
    let expected: BTreeMap<String, InventoryObservations> =
        serde_json::from_slice(&std::fs::read(&manifest)?)?;
    assert!(expected.len() >= 13);
    for (name, oracle) in expected {
        let got = inspect(&root.join(&name)).map_err(|err| anyhow::anyhow!("{name}: {err:?}"))?;
        assert_eq!(got, oracle, "{name}");
    }
    Ok(())
}

#[test]
fn route_lease_inventory_observation_budget_stays_bounded() {
    let leases = Value::Array(Vec::new());
    let routes = serde_json::json!({"routes": (0..(MAX_ISSUES + 2)).map(|i|
        serde_json::json!({"id": format!("route-{i}"), "receipt_id": format!("receipt-{i}"), "lease_ids": ["orphan"]})
    ).collect::<Vec<_>>()});
    let observed = observe(&routes, &leases, None);
    assert_eq!(observed.issues.len(), MAX_ISSUES);
    assert!(observed.overflow);
    assert!(!observed.input_unavailable);
}

#[test]
fn route_lease_lookup_scales_without_scanning_unowned_leases() {
    let count = 4096;
    let leases = Value::Array((0..count).map(|i| serde_json::json!({
        "id": format!("lease-{i}"), "consumer": format!("receipt-{i}"), "status": "refused"
    })).collect());
    let routes = serde_json::json!({"routes": (0..count).map(|i| serde_json::json!({
        "id":format!("route-{i}"), "receipt_id":format!("receipt-{i}"), "lease_ids":[format!("lease-{i}")]
    })).collect::<Vec<_>>()});
    assert_eq!(
        observe(&routes, &leases, None),
        InventoryObservations::default()
    );
}
