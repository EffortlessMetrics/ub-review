//! Diagnostic identity checks for the metadata written by cache warm.
//! Never use a path from a receipt or execute a cached command.
use serde::{Deserialize, de::DeserializeOwned};
use std::{fs, io::Read, path::Path};

use crate::version_probe::{Cleanup, ProbeState, VersionProbe};
use crate::{CORE_REVIEW_TOOLS, CacheWarmManifest, Config, ToolPolicy, is_core_review_tool};

const MAX_MANIFEST_BYTES: u64 = 256 * 1024;

/// A failed lookup must never broaden a requested revision to all trees.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum RuleScope {
    Any,
    Unresolved,
    Tree(String),
}

impl RuleScope {
    pub(crate) fn for_request(base: Option<&str>) -> Self {
        if base.is_some() {
            Self::Unresolved
        } else {
            Self::Any
        }
    }

    fn admits_tree(&self, tree: &str) -> bool {
        tree_id(tree)
            && (matches!(self, Self::Any)
                || matches!(self, Self::Tree(expected) if expected == tree))
    }
}

pub(crate) struct Metadata<'a> {
    root: &'a Path,
    profile_hash: &'a str,
    bound_tools: std::collections::BTreeSet<&'static str>,
}

fn within_limit(len: u64) -> bool {
    len <= MAX_MANIFEST_BYTES
}

fn read<T: DeserializeOwned>(root: &Path, dirs: &[&str]) -> Option<T> {
    let mut path = root.to_path_buf();
    for dir in dirs {
        path.push(dir);
        if !fs::symlink_metadata(&path).ok()?.is_dir() {
            return None;
        }
    }
    path.push("manifest.json");
    let meta = fs::symlink_metadata(&path).ok()?;
    if !meta.is_file() || !within_limit(meta.len()) {
        return None;
    }
    let mut bytes = Vec::new();
    fs::File::open(path)
        .ok()?
        .take(MAX_MANIFEST_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if !within_limit(bytes.len() as u64) {
        return None;
    }
    serde_json::from_slice(&bytes).ok()
}

fn tree_id(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|b| b.is_ascii_hexdigit())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ToolManifest {
    schema_version: u32,
    tool: String,
    command: String,
    version: Option<String>,
    probe_status: String,
    probe_cleanup: String,
    profile_hash: String,
    base_tree_sha: String,
}

impl ToolManifest {
    fn current(
        &self,
        scope: &RuleScope,
        metadata: &Metadata<'_>,
        tool: &ToolPolicy,
        probe: &VersionProbe,
    ) -> bool {
        self.schema_version == 1
            && self.tool == tool.id
            && self.command == tool.command
            && self.profile_hash == metadata.profile_hash
            && scope.admits_tree(&self.base_tree_sha)
            && probe.state == ProbeState::Valid
            && probe.cleanup == Cleanup::Reaped
            && self.probe_status == probe.state.label()
            && self.probe_cleanup == probe.cleanup.label()
            && self.version.is_some()
            && self.version == probe.version
    }
}

impl<'a> Metadata<'a> {
    pub(crate) fn new(root: &'a Path, profile_hash: &'a str, config: &Config) -> Self {
        // Warm selects by key and writes by ID. Both must identify one
        // and the same tool. Retain the valid keys once for the two caches.
        let mut bound_tools: std::collections::BTreeSet<_> = CORE_REVIEW_TOOLS
            .into_iter()
            .filter(|id| config.tools.contains_key(*id))
            .collect();
        for (key, tool) in &config.tools {
            if key != &tool.id {
                bound_tools.remove(key.as_str());
                bound_tools.remove(tool.id.as_str());
            }
        }
        Self {
            root,
            profile_hash,
            bound_tools,
        }
    }

    pub(crate) fn rule_hit(
        &self,
        scope: &RuleScope,
        tool: &ToolPolicy,
        probe: &VersionProbe,
    ) -> bool {
        self.bound_tools.contains(tool.id.as_str())
            && read::<ToolManifest>(self.root, &["rules", &tool.id])
                .is_some_and(|m| m.current(scope, self, tool, probe))
    }

    pub(crate) fn base_hit(
        &self,
        tree: &str,
        profile: &str,
        observations: &[(&ToolPolicy, VersionProbe)],
    ) -> bool {
        if !tree_id(tree) {
            return false;
        }
        let Some(manifest) = read::<CacheWarmManifest>(self.root, &["bases", tree]) else {
            return false;
        };
        let scope = RuleScope::Tree(tree.to_owned());
        let mut core = observations
            .iter()
            .filter(|(tool, _)| is_core_review_tool(&tool.id));
        manifest.schema_version == 1
            && manifest.profile == profile
            && manifest.profile_hash == self.profile_hash
            && manifest.base_tree_sha == tree
            && manifest.tools.len() == CORE_REVIEW_TOOLS.len()
            && manifest.tools.len() == core.clone().count()
            && self.bound_tools.len() == CORE_REVIEW_TOOLS.len()
            && core.all(|(tool, probe)| {
                manifest.tools.iter().any(|saved| {
                    saved.tool == tool.id
                        && saved.command == tool.command
                        && saved.status == "found"
                        && saved.version == probe.version
                        && saved.probe_status == probe.state.label()
                        && saved.probe_cleanup == probe.cleanup.label()
                }) && read::<ToolManifest>(self.root, &["bases", tree, &tool.id])
                    .is_some_and(|leaf| leaf.current(&scope, self, tool, probe))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Result;
    use serde_json::{Value, json};

    #[test]
    fn metadata_binds_only_unique_core_config_keys() -> Result<()> {
        use anyhow::Context;
        let root = Path::new("unused");
        let mut config = Config::default();
        let mut expected = CORE_REVIEW_TOOLS
            .into_iter()
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(Metadata::new(root, "hash", &config).bound_tools, expected);
        let tool = config.tools.get("tokmd").context("tokmd")?.clone();
        config.tools.insert("other".to_owned(), tool.clone());
        expected.remove("tokmd");
        assert_eq!(Metadata::new(root, "hash", &config).bound_tools, expected);
        config.tools.remove("other");
        config.tools.remove("tokmd");
        assert_eq!(Metadata::new(root, "hash", &config).bound_tools, expected);
        config.tools.insert("tokmd".to_owned(), tool);
        config.tools.get_mut("ripr").context("ripr")?.id = "tokmd".to_owned();
        expected.remove("ripr");
        assert_eq!(Metadata::new(root, "hash", &config).bound_tools, expected);
        config.tools.get_mut("tokmd").context("tokmd")?.id = "ripr".to_owned();
        assert_eq!(Metadata::new(root, "hash", &config).bound_tools, expected);
        Ok(())
    }

    #[test]
    fn manifest_reader_requires_regular_bounded_files() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let file = root.join("manifest.json");
        assert!(within_limit(MAX_MANIFEST_BYTES - 1));
        assert!(within_limit(MAX_MANIFEST_BYTES));
        assert!(!within_limit(MAX_MANIFEST_BYTES + 1));
        for offset in [-1_i64, 0, 1] {
            let len = MAX_MANIFEST_BYTES.saturating_add_signed(offset);
            let mut data = b"{}".to_vec();
            data.resize(usize::try_from(len)?, b' ');
            fs::write(&file, data)?;
            assert_eq!(read::<Value>(root, &[]), (offset <= 0).then(|| json!({})));
        }
        let missing = root.join("missing");
        assert_eq!(read::<Value>(&missing, &[]), None);
        fs::create_dir_all(missing.join("manifest.json"))?;
        assert_eq!(read::<Value>(&missing, &[]), None);
        Ok(())
    }

    #[test]
    fn rule_scope_preserves_unresolved_requests() {
        let missing = RuleScope::for_request(Some("missing-revision"));
        assert_eq!(missing, RuleScope::Unresolved);
        let tree = "d".repeat(40);
        let other = "e".repeat(64);
        let any = RuleScope::for_request(None);
        assert_eq!(any, RuleScope::Any);
        let resolved = RuleScope::Tree(tree.clone());
        for (scope, expected) in [
            (missing, [false, false, false]),
            (any, [true, true, false]),
            (resolved, [true, false, false]),
        ] {
            let actual = [&tree[..], &other[..], "bad"].map(|tree| scope.admits_tree(tree));
            assert_eq!(actual, expected, "{scope:?}");
        }
    }

    #[test]
    fn rule_hit_requires_the_current_successful_probe_and_exact_identity() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let config = crate::Config::default();
        let tool = &config.tools["tokmd"];
        let tree = "a".repeat(40);
        let hash = "f".repeat(64);
        let metadata = Metadata::new(root, &hash, &config);
        let probe = VersionProbe {
            state: ProbeState::Valid,
            cleanup: Cleanup::Reaped,
            version: Some("tokmd 1.15.0".to_owned()),
        };
        let path = root.join("rules/tokmd");
        fs::create_dir_all(&path)?;
        let path = path.join("manifest.json");
        let original = json!({
            "schema_version": 1, "tool": tool.id, "command": tool.command,
            "version": probe.version, "probe_status": probe.state.label(),
            "probe_cleanup": probe.cleanup.label(), "profile_hash": hash, "base_tree_sha": tree
        });
        fs::write(&path, serde_json::to_vec(&original)?)?;
        assert!(metadata.rule_hit(&RuleScope::Tree(tree.clone()), tool, &probe));
        assert!(metadata.rule_hit(&RuleScope::Any, tool, &probe));
        assert!(!metadata.rule_hit(&RuleScope::Tree("b".repeat(40)), tool, &probe));
        for (key, value) in [
            ("schema_version", json!(2)),
            ("tool", json!("other")),
            ("command", json!("some-other-tokmd")),
            ("version", json!(null)),
            ("version", json!("tokmd 1.0")),
            ("probe_status", json!("timeout")),
            ("probe_cleanup", json!("unknown")),
            ("profile_hash", json!("0".repeat(64))),
            ("base_tree_sha", json!("bad")),
            ("extra", json!(1)),
        ] {
            let mut changed = original.clone();
            changed[key] = value;
            fs::write(&path, serde_json::to_vec(&changed)?)?;
            assert!(!metadata.rule_hit(&RuleScope::Any, tool, &probe), "{key}");
        }
        fs::write(&path, serde_json::to_vec(&original)?)?;
        assert!(metadata.rule_hit(&RuleScope::Tree(tree.clone()), tool, &probe));
        Ok(())
    }

    #[test]
    fn tree_id_accepts_full_object_ids_only() {
        for len in [39, 40, 41, 63, 64, 65] {
            assert_eq!(tree_id(&"a".repeat(len)), matches!(len, 40 | 64));
        }
        assert!(!tree_id(&"../".repeat(12)));
        assert!(!tree_id(&"x".repeat(40)));
    }

    #[cfg(unix)]
    #[test]
    fn manifest_reader_refuses_a_linked_leaf_or_subdirectory() -> Result<()> {
        use std::os::unix::fs::symlink;
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        fs::create_dir(root.join("real"))?;
        fs::write(root.join("real/manifest.json"), b"{}")?;
        symlink(root.join("real"), root.join("alias"))?;
        symlink(root.join("real/manifest.json"), root.join("manifest.json"))?;
        assert_eq!(read::<Value>(root, &["real"]), Some(json!({})));
        assert_eq!(read::<Value>(root, &["alias"]), None);
        assert_eq!(read::<Value>(root, &[]), None);
        Ok(())
    }
}
