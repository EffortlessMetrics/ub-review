use super::*;
use crate::revision_identity::{CommitTree, ReviewSemantics};
use anyhow::Context;
use serde_json::{Value, json};

fn identity(merge: bool) -> Result<RevisionIdentity> {
    let base = CommitTree::new("base", &"1".repeat(40), &"2".repeat(40))?;
    let head = CommitTree::new("head", &"3".repeat(40), &"4".repeat(40))?;
    let group = CommitTree::new("merge", &"5".repeat(40), &"6".repeat(40))?;
    RevisionIdentity::new(
        base,
        head.clone(),
        if merge { group.clone() } else { head },
        merge.then_some(group),
        if merge {
            ReviewSemantics::MergeResult
        } else {
            ReviewSemantics::CandidateHead
        },
        &"a".repeat(64),
        &"b".repeat(64),
    )
}

fn policy() -> Value {
    json!({
        "schema":"ub-review.required_policy.v1",
        "policy_sha256":"c".repeat(64),
        "obligations":[
            {"id":"sensor:format","executor":"rustfmt-1.95.0"},
            {"id":"proof:cli","executor":"cargo-test-1.95.0"}
        ]
    })
}

fn facts(revision: &RevisionIdentity) -> Value {
    let receipt = |id: &str, executor: &str, digest: &str| {
        json!({
            "id":id,"terminal":{"state":"receipt","revision":revision.revision_ref(),
                "policy_sha256":"c".repeat(64),"executor":executor,"receipt_sha256":digest.repeat(64),
                "verdict":"satisfied"}
        })
    };
    json!({
        "schema":"ub-review.terminal_facts.v1",
        "revision":revision.revision_ref(),
        "required":[receipt("sensor:format","rustfmt-1.95.0","d"),receipt("proof:cli","cargo-test-1.95.0","e")],
        "review":{"state":"disabled"},
        "delivery":{"state":"not_needed"},
        "health":"complete"
    })
}

fn confirmation(revision: &RevisionIdentity) -> Result<Value> {
    Ok(
        json!({"state":"confirmed","revision":revision.revision_ref(),
        "pr_head_commit":revision.candidate_head_commit()?,"receipt_sha256":"f".repeat(64)}),
    )
}

fn reduce(revision: &RevisionIdentity, config: &Value, work: &Value) -> Result<Value> {
    let config: RequiredPolicy = RequiredPolicy::parse(&serde_json::to_vec(&config)?)?;
    let work: TerminalFacts = TerminalFacts::parse(&serde_json::to_vec(&work)?)?;
    let admission = revision.canonical_form();
    let outcome = finalize(&admission, &config, &work)?;
    let bytes = serde_json::to_vec(&outcome)?;
    assert_eq!(verify(&admission, &config, &work, &bytes)?, outcome);
    Ok(serde_json::from_slice(&bytes)?)
}

fn missing(work: &mut Value) {
    work["required"] = json!([work["required"][0]]);
}

#[test]
fn all_review_ci_delivery_combinations_preserve_frozen_evidence() -> Result<()> {
    let revision = identity(false)?;
    let config = policy();
    let mut digests = std::collections::BTreeSet::new();
    for ci in ["pass", "fail", "not_proven"] {
        let mut work = facts(&revision);
        match ci {
            "fail" => work["required"][1]["terminal"]["verdict"] = json!("violation"),
            "not_proven" => missing(&mut work),
            _ => {}
        }
        let frozen = reduce(&revision, &config, &work)?;
        assert_eq!(frozen["schema"], "ub-review.finalized_outcome.v1");
        assert_eq!(frozen["revision"], json!(revision.revision_ref()));
        assert_eq!(frozen["review_result"], "not_proven");
        assert_eq!(frozen["review_availability"], "disabled");
        assert_eq!(frozen["ci_evidence_result"], ci);
        assert_eq!(
            frozen["run_result"],
            match ci {
                "fail" => "code_failure",
                "pass" => "success",
                _ => "evidence_unavailable",
            }
        );
        let digest = frozen["ci_inputs_sha256"].as_str().context("digest")?;
        assert_eq!(digest.len(), 64);
        assert!(digests.insert(digest.to_owned()));
        for review in ["clean", "findings", "limited", "not_proven"] {
            work["review"] = json!({"state":"evaluated","policy":"advisory","result":review});
            for delivery in ["not_needed", "prepared", "confirmed", "failed"] {
                work["delivery"] = if delivery == "confirmed" {
                    confirmation(&revision)?
                } else {
                    json!({"state":delivery})
                };
                let joined = reduce(&revision, &config, &work)?;
                assert_eq!(joined["review_result"], review);
                assert_eq!(joined["review_availability"], "evaluated");
                assert_eq!(joined["delivery_result"], delivery);
                assert_eq!(joined["ci_evidence_result"], ci);
                assert_eq!(joined["ci_inputs_sha256"], digest);
                assert_eq!(joined["obligations"], frozen["obligations"]);
                let run = match (ci, delivery) {
                    ("fail", _) => "code_failure",
                    (_, "failed") => "delivery_failure",
                    ("pass", "not_needed" | "confirmed") => "success",
                    _ => "evidence_unavailable",
                };
                assert_eq!(joined["run_result"], run, "{ci} {review} {delivery}");
            }
        }
    }
    Ok(())
}

#[test]
fn inventory_is_external_and_order_independent_even_on_simultaneous_failures() -> Result<()> {
    let revision = identity(false)?;
    let mut config = policy();
    let mut work = facts(&revision);
    work["required"][0]["terminal"]["verdict"] = json!("violation");
    work["required"][1]["terminal"] = json!({"state":"unavailable","reason":"timed_out"});
    let original = reduce(&revision, &config, &work)?;
    assert_eq!(original["ci_evidence_result"], "fail");
    assert_eq!(
        original["obligations"],
        json!([
            {"id":"proof:cli","result":{"unavailable":"timed_out"}},
            {"id":"sensor:format","result":"violation"}
        ])
    );
    work["required"]
        .as_array_mut()
        .context("receipts")?
        .reverse();
    assert_eq!(reduce(&revision, &config, &work)?, original);
    config["obligations"]
        .as_array_mut()
        .context("policy")?
        .reverse();
    assert_eq!(reduce(&revision, &config, &work)?, original);
    work["health"] = json!("internal_failure");
    work["delivery"] = json!({"state":"failed"});
    let internal = reduce(&revision, &config, &work)?;
    assert_eq!(internal["run_result"], "internal_failure");
    assert_eq!(internal["delivery_result"], "failed");
    assert_eq!(internal["ci_evidence_result"], "fail");
    assert_eq!(internal["ci_inputs_sha256"], original["ci_inputs_sha256"]);
    work["required"] = json!([]);
    let absent = reduce(&revision, &config, &work)?;
    assert_eq!(absent["ci_evidence_result"], "not_proven");
    assert_eq!(
        absent["obligations"][0]["result"],
        json!({"unavailable":"missing"})
    );
    config["obligations"] = json!([]);
    assert_eq!(
        reduce(&revision, &config, &work)?["ci_evidence_result"],
        "not_proven"
    );
    Ok(())
}

#[test]
fn stale_or_mismatched_receipts_supply_neither_pass_nor_violation() -> Result<()> {
    let revision = identity(true)?;
    let other = identity(false)?;
    let config = policy();
    let mut work = facts(&revision);
    let original = reduce(&revision, &config, &work)?;
    let mut wrong = revision.revision_ref();
    wrong.digest = "f".repeat(64);
    let mut null_ref = revision.revision_ref();
    null_ref.reviewed_commit = "0".repeat(40);
    let source = work["required"][0]["terminal"].clone();
    for (field, value, reason) in [
        ("revision", json!(other.revision_ref()), "stale_revision"),
        ("revision", json!(wrong), "stale_revision"),
        ("revision", json!(null_ref), "invalid_receipt"),
        ("policy_sha256", json!("d".repeat(64)), "policy_mismatch"),
        ("executor", json!("another-tool"), "executor_mismatch"),
        ("receipt_sha256", json!("D".repeat(64)), "invalid_receipt"),
        ("receipt_sha256", json!("0".repeat(64)), "invalid_receipt"),
        ("receipt_sha256", json!("a".repeat(63)), "invalid_receipt"),
    ] {
        for verdict in ["satisfied", "violation"] {
            let terminal = &mut work["required"][0]["terminal"];
            *terminal = source.clone();
            terminal[field] = value.clone();
            terminal["verdict"] = json!(verdict);
            let changed = reduce(&revision, &config, &work)?;
            assert_eq!(changed["ci_evidence_result"], "not_proven", "{field}");
            assert_eq!(changed["run_result"], "evidence_unavailable");
            assert_eq!(
                changed["obligations"][1]["result"],
                json!({"unavailable":reason})
            );
            assert_ne!(original["ci_inputs_sha256"], changed["ci_inputs_sha256"]);
        }
    }
    assert!(reduce(&other, &config, &work).is_err());
    Ok(())
}

#[test]
fn exact_group_ci_never_authorizes_delivery_to_a_constituent_pr() -> Result<()> {
    let group = CommitTree::new("group", &"5".repeat(40), &"6".repeat(40))?;
    let revision = RevisionIdentity::new(
        CommitTree::new("base", &"1".repeat(40), &"2".repeat(40))?,
        group.clone(),
        group.clone(),
        Some(group),
        ReviewSemantics::MergeGroup,
        &"a".repeat(64),
        &"b".repeat(64),
    )?;
    let mut work = facts(&revision);
    let frozen = reduce(&revision, &policy(), &work)?;
    assert_eq!(frozen["delivery_result"], "not_needed");
    assert_eq!(frozen["run_result"], "success");
    assert!(confirmation(&revision).is_err());
    for claimed in ["3".repeat(40), "5".repeat(40)] {
        work["delivery"] = json!({"state":"confirmed","revision":revision.revision_ref(),
            "pr_head_commit":claimed,"receipt_sha256":"f".repeat(64)});
        let changed = reduce(&revision, &policy(), &work)?;
        assert_eq!(changed["ci_inputs_sha256"], frozen["ci_inputs_sha256"]);
        assert_eq!(changed["delivery_result"], "failed");
        assert_eq!(changed["run_result"], "delivery_failure");
    }
    Ok(())
}

#[test]
fn only_the_admitted_merge_and_its_actual_pr_head_can_confirm_delivery() -> Result<()> {
    let revision = identity(true)?;
    let config = policy();
    let mut work = facts(&revision);
    work["delivery"] = confirmation(&revision)?;
    let confirmed = reduce(&revision, &config, &work)?;
    assert_eq!(confirmed["delivery_result"], "confirmed");
    assert_eq!(confirmed["run_result"], "success");
    for (key, value) in [
        ("revision", json!(identity(false)?.revision_ref())),
        (
            "pr_head_commit",
            json!(revision.revision_ref().reviewed_commit),
        ),
        ("receipt_sha256", json!("not-a-digest")),
    ] {
        work["delivery"] = confirmation(&revision)?;
        work["delivery"][key] = value;
        let failed = reduce(&revision, &config, &work)?;
        assert_eq!(failed["delivery_result"], "failed");
        assert_eq!(failed["run_result"], "delivery_failure");
        assert_eq!(failed["ci_inputs_sha256"], confirmed["ci_inputs_sha256"]);
        assert_eq!(failed["ci_evidence_result"], "pass");
    }
    Ok(())
}

#[test]
fn unavailable_coverage_cannot_become_a_code_defect() -> Result<()> {
    let revision = identity(false)?;
    let config = policy();
    let mut work = facts(&revision);
    let original = reduce(&revision, &config, &work)?;
    for reason in [
        "provider_unavailable",
        "malformed_response",
        "runner_unavailable",
    ] {
        for (policy, expected) in [
            ("advisory", "success"),
            ("required", "evidence_unavailable"),
        ] {
            work["review"] = json!({"state":"unavailable","reason":reason,"policy":policy});
            let joined = reduce(&revision, &config, &work)?;
            assert_eq!(joined["review_result"], "not_proven");
            assert_eq!(joined["review_availability"], json!({"unavailable":reason}));
            assert_eq!(joined["ci_evidence_result"], "pass");
            assert_eq!(joined["ci_inputs_sha256"], original["ci_inputs_sha256"]);
            assert_eq!(joined["run_result"], expected);
        }
    }
    for result in ["clean", "findings", "limited", "not_proven"] {
        work["review"] = json!({"state":"evaluated","result":result,"policy":"required"});
        let summary = reduce(&revision, &config, &work)?;
        assert_eq!(
            summary["run_result"],
            if matches!(result, "clean" | "findings") {
                "success"
            } else {
                "evidence_unavailable"
            }
        );
        assert_eq!(summary["ci_evidence_result"], "pass");
    }
    work["review"] = json!({"state":"disabled"});
    for problem in ["runner_unavailable", "analyzer_unavailable"] {
        work["health"] = json!(problem);
        let degraded = reduce(&revision, &config, &work)?;
        assert_eq!(degraded["run_result"], "evidence_unavailable");
        assert_eq!(degraded["ci_evidence_result"], "pass");
        assert_eq!(degraded["ci_inputs_sha256"], original["ci_inputs_sha256"]);
    }
    work["health"] = json!("complete");
    for reason in [
        "missing",
        "invalid_receipt",
        "timed_out",
        "unsupported",
        "deferred",
        "runner_unavailable",
        "analyzer_unavailable",
    ] {
        work["required"][0]["terminal"] = json!({"state":"unavailable","reason":reason});
        let gap = reduce(&revision, &config, &work)?;
        assert_eq!(gap["ci_evidence_result"], "not_proven");
        assert_eq!(gap["run_result"], "evidence_unavailable");
        assert_eq!(
            gap["obligations"][1]["result"],
            json!({"unavailable":reason})
        );
        assert_ne!(gap["ci_inputs_sha256"], original["ci_inputs_sha256"]);
    }
    Ok(())
}

#[test]
fn incomplete_malformed_or_injected_inputs_fail_closed() -> Result<()> {
    let revision = identity(false)?;
    let config = policy();
    let mut work = facts(&revision);
    work["delivery"] = confirmation(&revision)?;
    for field in [
        "schema", "revision", "required", "review", "delivery", "health",
    ] {
        let mut changed = work.clone();
        changed.as_object_mut().context("facts")?.remove(field);
        assert!(reduce(&revision, &config, &changed).is_err(), "{field}");
    }
    for (path, bad) in [
        ("/schema", json!("ub-review.terminal_facts.v2")),
        ("/health", json!("maybe")),
        ("/review/state", json!("clean")),
        ("/delivery/state", json!("pending")),
        ("/delivery/pr_head_commit", Value::Null),
        ("/required", Value::Null),
        ("/required/0/terminal/verdict", json!("finding")),
        ("/required/0/terminal/state", json!("model")),
        ("/required/0/terminal/executor", Value::Null),
        ("/required/1/id", json!("sensor:format")),
        ("/required/1/id", json!("unregistered-check")),
    ] {
        let mut changed = work.clone();
        *changed.pointer_mut(path).context("facts path")? = bad;
        assert!(reduce(&revision, &config, &changed).is_err(), "{path}");
    }
    for path in [
        "",
        "/revision",
        "/review",
        "/delivery",
        "/required/0",
        "/required/0/terminal",
        "/required/0/terminal/revision",
    ] {
        let mut changed = work.clone();
        changed.pointer_mut(path).context("facts path")?["model_verdict"] = json!("clean");
        assert!(reduce(&revision, &config, &changed).is_err(), "{path}");
    }
    for (path, bad) in [
        ("/schema", json!("ub-review.required_policy.v2")),
        ("/policy_sha256", json!("b".repeat(65))),
        ("/policy_sha256", json!("bZ".repeat(32))),
        ("/obligations", Value::Null),
        ("/obligations/0/id", json!("")),
        ("/obligations/0/executor", json!("bad identity")),
        ("/obligations/1/id", json!("sensor:format")),
    ] {
        let mut changed = config.clone();
        *changed.pointer_mut(path).context("policy path")? = bad;
        assert!(reduce(&revision, &changed, &work).is_err(), "{path}");
    }
    let mut injected = config.clone();
    injected["obligations"][0]["review_result"] = json!("clean");
    assert!(reduce(&revision, &injected, &work).is_err());
    Ok(())
}

#[test]
fn verification_recomputes_the_entire_record_and_recognizes_only_this_version() -> Result<()> {
    let revision = identity(false)?;
    let admission = revision.canonical_form();
    let config: RequiredPolicy = RequiredPolicy::parse(&serde_json::to_vec(&policy())?)?;
    let work: TerminalFacts = TerminalFacts::parse(&serde_json::to_vec(&facts(&revision))?)?;
    assert!(finalize("HEAD", &config, &work).is_err());
    let result = finalize(&admission, &config, &work)?;
    let raw = serde_json::to_string(&result)?;
    let duplicate = raw.replacen('{', r#"{"run_result":"success","#, 1);
    assert!(verify(&admission, &config, &work, duplicate.as_bytes()).is_err());
    let original = serde_json::to_value(&result)?;
    for (key, forgery) in [
        ("schema", json!("ub-review.finalized_outcome.v2")),
        ("revision", json!(identity(true)?.revision_ref())),
        ("ci_evidence_result", json!("fail")),
        ("ci_evidence_result", json!("green")),
        ("ci_inputs_sha256", json!("0".repeat(64))),
        ("obligations", json!([])),
        ("review_result", json!("clean")),
        ("review_availability", json!("evaluated")),
        ("delivery_result", json!("confirmed")),
        ("run_result", json!("code_failure")),
        ("gate_conclusion", json!("pass")),
    ] {
        let mut changed = original.clone();
        changed[key] = forgery;
        assert!(
            verify(&admission, &config, &work, &serde_json::to_vec(&changed)?).is_err(),
            "{key}"
        );
    }
    Ok(())
}

#[test]
fn review_and_delivery_preserve_absence_and_the_separate_pr_head() -> Result<()> {
    assert_eq!(
        Review::Disabled {}.summary(),
        (ReviewResult::NotProven, ReviewAvailability::Disabled, false)
    );
    let unavailable = Review::Unavailable {
        policy: ReviewPolicy::Required,
        reason: ReviewGap::ProviderUnavailable,
    };
    assert_eq!(
        unavailable.summary(),
        (
            ReviewResult::NotProven,
            ReviewAvailability::Unavailable(ReviewGap::ProviderUnavailable),
            true
        )
    );
    let findings = Review::Evaluated {
        policy: ReviewPolicy::Required,
        result: ReviewResult::Findings,
    };
    assert_eq!(
        findings.summary(),
        (ReviewResult::Findings, ReviewAvailability::Evaluated, false)
    );
    for (policy, incomplete) in [
        (ReviewPolicy::Required, true),
        (ReviewPolicy::Advisory, false),
    ] {
        assert_eq!(
            Review::PartialFindings { policy }.summary(),
            (
                ReviewResult::Findings,
                ReviewAvailability::Partial,
                incomplete
            )
        );
    }
    let merge = identity(true)?;
    let post = Delivery::Confirmed {
        revision: merge.revision_ref(),
        pr_head_commit: "3".repeat(40),
        receipt_sha256: "a".repeat(64),
    };
    assert_eq!(post.result(&merge), DeliveryResult::Confirmed);
    assert_eq!(post.result(&identity(false)?), DeliveryResult::Failed);
    assert_eq!(
        Delivery::Prepared {}.result(&merge),
        DeliveryResult::Prepared
    );
    assert_eq!(
        Delivery::NotNeeded {}.result(&merge),
        DeliveryResult::NotNeeded
    );
    assert_eq!(Delivery::Failed {}.result(&merge), DeliveryResult::Failed);
    let work = TerminalFacts(Facts {
        schema: FactsSchema::V1,
        revision: merge.revision_ref(),
        required: vec![],
        review: findings,
        delivery: post,
        health: RunHealth::Complete,
    });
    let config: RequiredPolicy = RequiredPolicy::parse(&serde_json::to_vec(&policy())?)?;
    let actual = finalize(&merge.canonical_form(), &config, &work)?;
    let expected = FinalizedOutcome(Record {
        schema: OutcomeSchema::V1,
        revision: merge.revision_ref(),
        ci_inputs_sha256: evidence::freeze(&merge.revision_ref(), &config, &[])?.digest,
        ci_evidence_result: CiEvidenceResult::NotProven,
        obligations: serde_json::from_value(json!([
            {"id":"proof:cli","result":{"unavailable":"missing"}},
            {"id":"sensor:format","result":{"unavailable":"missing"}}
        ]))?,
        review_result: ReviewResult::Findings,
        review_availability: ReviewAvailability::Evaluated,
        delivery_result: DeliveryResult::Confirmed,
        run_result: RunResult::EvidenceUnavailable,
    });
    assert_eq!(actual, expected);
    Ok(())
}

#[test]
fn v1_requires_named_records_and_string_tokens_even_if_serde_accepts_aliases() -> Result<()> {
    let revision = identity(false)?;
    let config = policy();
    let work = facts(&revision);
    let mut asserted = reduce(&revision, &config, &work)?;
    asserted["ci_evidence_result"] = json!({"pass":null});
    let typed_policy: RequiredPolicy = RequiredPolicy::parse(&serde_json::to_vec(&config)?)?;
    let typed_facts: TerminalFacts = TerminalFacts::parse(&serde_json::to_vec(&work)?)?;
    assert!(
        verify(
            &revision.canonical_form(),
            &typed_policy,
            &typed_facts,
            &serde_json::to_vec(&asserted)?
        )
        .is_err(),
        "an enum object cannot claim the string pass"
    );
    for (path, bad) in [
        ("/schema", json!({"ub-review.terminal_facts.v1":null})),
        ("/health", json!({"complete":null})),
        ("/required/0/terminal/verdict", json!({"satisfied":null})),
        (
            "/revision",
            json!([revision.identity_digest(), "candidate_head", "3".repeat(40)]),
        ),
    ] {
        let mut alias = work.clone();
        *alias.pointer_mut(path).context("input path")? = bad;
        assert!(reduce(&revision, &config, &alias).is_err(), "{path}");
    }
    let mut alias = config.clone();
    alias["obligations"][0] = json!(["sensor:format", "rustfmt-1.95.0"]);
    assert!(reduce(&revision, &alias, &work).is_err());
    Ok(())
}
