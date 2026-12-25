//! Replay physical confirmations for a saved summary. A replacement digest
//! cannot turn a submission attempt into a reconciled, submitted review.
//! No URL, checkout or path supplied by the receipt is consulted.
use super::*;
use crate::revision_identity::{CommitTree, RevisionIdentity};
use serde_json::{Value, json};

pub(crate) struct Records<'a> {
    pub(crate) identity: &'a RevisionIdentity,
    pub(crate) files: BTreeMap<&'static str, Value>,
}

type Confirmed<'a> = (&'a PlannedDelivery, &'a str);

// The writer still supports standalone pre-transaction reviews. A current
// packet has explicit compiler-selected surfaces, even when private
// observations share an inline comment's anchor.
fn current_plan(review: &GitHubReview, head: &str, graph: &Value) -> Result<Vec<PlannedDelivery>> {
    let mut selected = BTreeSet::new();
    for topic in graph["topics"].as_array().context("missing topics")? {
        if topic["delivery"] != "inline-candidate" {
            continue;
        }
        let path = normalize_repo_path(topic["path"].as_str().context("missing path")?);
        let line = topic["anchor"].as_u64().context("missing line")?;
        let parent = &topic["planned_thread_id"];
        let valid = match topic["planned_action"].as_str() {
            Some("inline") => parent.is_null(),
            Some("reply") => parent.is_string() && positive_delivery_id(parent).is_some(),
            _ => false,
        };
        ensure!(
            valid && selected.insert((path, line)),
            "ambiguous public delivery anchor"
        );
    }
    for comment in &review.comments {
        ensure!(
            selected.remove(&(normalize_repo_path(&comment.path), u64::from(comment.line))),
            "missing selected surface for delivery"
        );
    }
    build_planned_deliveries(review, head, Some(graph))
}

impl Records<'_> {
    fn get(&self, file: &str) -> Result<&Value> {
        self.files
            .get(file)
            .with_context(|| format!("missing delivery input {file}"))
    }

    fn head(&self) -> Result<&str> {
        self.identity.candidate_head_commit()
    }

    pub(crate) fn check(
        &self,
        gate: &Value,
        receipt: &Value,
        intent: Value,
        mut graph: Value,
        decision_digest: &str,
    ) -> Result<()> {
        let review: GitHubReview = serde_json::from_value(intent)?;
        let payload = github_review_post_payload(&review)?;
        let count = review.comments.len();
        let head = self.head()?;
        let response = &receipt["response"];
        let confirmation = &response["delivery_confirmation"];
        let kind = &confirmation["kind"];
        let grouped = kind == "submitted_review";
        ensure!(
            (grouped || kind == "reconciled_comments")
                && *confirmation
                    == json!({
                        "kind":kind, "exact_head_sha":head, "planned_count":count,
                        "confirmed_count":count, "decisions_sha256":decision_digest,
                    })
                && self.get("github-review-post-payload.json")? == &json!(payload)
                && receipt["review_event"] == review.event
                && receipt["review_body_bytes"] == review.body.len()
                && receipt["review_comment_count"] == count
                && receipt["comments"] == count
                && receipt["off_diff_comment_count"] == 0
                && receipt["http_status"]
                    .as_u64()
                    .is_some_and(|s| (200..300).contains(&s))
                && [
                    "repo_valid",
                    "review_json_exists",
                    "review_json_valid",
                    "token_present",
                    "payload_written"
                ]
                .iter()
                .all(|k| receipt[*k] == true),
            "unverified delivery confirmation"
        );
        let revision = self.identity.revision_ref();
        let label = graph["head_sha"]
            .as_str()
            .context("missing graph label")?
            .to_owned();
        let merged = revision.semantics == "merge_result";
        if merged {
            self.merge_binding(&review)?;
            ensure!(
                label == "HEAD" || label == head || label == revision.reviewed_commit,
                "foreign merge graph"
            );
        } else {
            let literal =
                matches!(label.len(), 40 | 64) && label.bytes().all(|c| c.is_ascii_hexdigit());
            ensure!(
                !label.is_empty() && (!literal || label == head),
                "foreign graph label"
            );
        }
        // The run already bound the graph to the admission and saved plan.
        // Normalize only this private copy, just as the transport does.
        for topic in graph["topics"]
            .as_array_mut()
            .context("missing graph topics")?
        {
            ensure!(
                topic["head_sha"] == label
                    || (merged
                        && (topic["head_sha"] == head
                            || topic["head_sha"] == revision.reviewed_commit)),
                "foreign delivery topic"
            );
            topic["head_sha"] = json!(head);
        }
        let plan = current_plan(&review, head, &graph)?;
        let decisions = self
            .get("delivery-retry-decisions.json")?
            .as_array()
            .context("missing decisions")?;
        ensure!(decisions.len() == count, "wrong number of decisions");
        let mut comments = BTreeSet::new();
        let mut claims = BTreeSet::new();
        let (mut pending, mut replies, mut prior, mut prior_replies) =
            (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        for (row, item) in decisions.iter().zip(&plan) {
            let observation = &row["observation"];
            let id = &observation["comment_id"];
            let comment = id.as_str().context("missing physical comment id")?;
            ensure!(
                row["identity"] == json!(item)
                    && row["status"] == "confirmed_current_head"
                    && positive_delivery_id(id).is_some()
                    && item.source_thread_id() != Some(comment)
                    && comments.insert(comment)
                    && claims.insert(item.claim_id()),
                "reused or invalid delivery identity"
            );
            let target = match (item.action(), observation["source"].as_str()) {
                (DeliveryAction::Inline, Some("pending_review")) => &mut pending,
                (DeliveryAction::Reply, Some("new_reply")) => &mut replies,
                (DeliveryAction::Inline, Some("current_comment")) => &mut prior,
                (DeliveryAction::Reply, Some("current_comment")) => &mut prior_replies,
                _ => bail!("invalid physical observation"),
            };
            target.push((item, comment));
        }
        let attempted = grouped || !replies.is_empty();
        let reserved = self.files.contains_key("delivery-attempt.json");
        ensure!(
            gate["delivery_attempt"]
                == if attempted {
                    "attempted"
                } else {
                    "not_attempted"
                },
            "incorrect delivery attempt"
        );
        self.reservation(receipt, &payload, attempted || reserved)?;
        if !prior.is_empty() {
            let recon = self.get("delivery-reconciliation.json")?;
            let review_id = json_identifier(recon, "review_id", "prior review")?;
            self.transaction(&prior, &review_id, false)?;
        }
        if !prior_replies.is_empty() && reserved && !attempted {
            self.replies(&prior_replies)?;
        }
        if !replies.is_empty() {
            self.replies(&replies)?;
        }
        let body = body_after_confirmed_delivery(&review, &payload.body, &plan, &plan)?;
        if grouped {
            ensure!(count == 0 || !pending.is_empty(), "empty pending review");
            self.grouped(receipt, &pending, &payload, &plan, &body)
        } else {
            let mut expected = if let Some((_, id)) = replies.last() {
                json!({"state":"commented", "id":id})
            } else {
                json!({"state":"already_delivered"})
            };
            expected["delivery_confirmation"] = confirmation.clone();
            ensure!(
                count != 0
                    && pending.is_empty()
                    && *response == expected
                    && (repeats_inline_findings(&payload.body, &review.comments)
                        || body
                            .lines()
                            .map(str::trim)
                            .all(|s| matches!(s, "" | "## Findings" | "## Confirmed findings"))),
                "replies cannot confirm a separate review body"
            );
            Ok(())
        }
    }

    fn reservation(
        &self,
        receipt: &Value,
        payload: &GitHubReviewPostPayload,
        expected: bool,
    ) -> Result<()> {
        let repo = receipt["repo"]
            .as_str()
            .filter(|s| is_valid_repo_slug(s))
            .context("invalid repo")?;
        let pull = receipt["pull_number"]
            .as_u64()
            .filter(|n| *n > 0)
            .context("invalid pull")?;
        if expected {
            let attempt = self.get("delivery-attempt.json")?;
            let api = attempt["api"]
                .as_str()
                .context("missing attempted target")?;
            let host = api
                .strip_prefix("https://")
                .or_else(|| api.strip_prefix("http://"))
                .context("invalid API")?;
            ensure!(
                !host.is_empty()
                    && !host.starts_with('/')
                    && !host.ends_with('/')
                    && !host.contains(['?', '#', '@'])
                    && !host.contains(char::is_whitespace)
                    && *attempt == delivery_attempt(api, repo, pull, self.head()?, payload)?,
                "delivery attempt mismatch"
            );
        } else {
            ensure!(
                ![
                    "delivery-transaction.json",
                    "delivery-reconciliation.json",
                    "delivery-receipts.json",
                    "delivery-reply-receipts.json",
                    "delivery-reply-payload.json",
                    "delivery-pending-review-payload.json",
                    "delivery-submit-review-payload.json"
                ]
                .iter()
                .any(|k| self.files.contains_key(k)),
                "missing prior delivery attempt"
            );
        }
        Ok(())
    }

    fn replies(&self, expected: &[Confirmed<'_>]) -> Result<()> {
        let receipts = self
            .get("delivery-reply-receipts.json")?
            .as_array()
            .context("reply receipts missing")?;
        ensure!(
            receipts.len() == expected.len(),
            "reply receipt count mismatch"
        );
        for (receipt, (item, id)) in receipts.iter().zip(expected) {
            let mut value = json!(item);
            value["schema"] = json!(REPLY_DELIVERY_RECEIPT_SCHEMA);
            value["confirmed_head_sha"] = json!(self.head()?);
            value["comment_id"] = json!(id);
            if let Some(review_id) = receipt.get("review_id") {
                ensure!(
                    review_id.is_string() && positive_delivery_id(review_id).is_some(),
                    "invalid reply review id"
                );
                value["review_id"] = review_id.clone();
            }
            ensure!(*receipt == value, "reply receipt mismatch");
        }
        Ok(())
    }

    fn transaction(
        &self,
        expected: &[Confirmed<'_>],
        review_id: &str,
        grouped: bool,
    ) -> Result<()> {
        let plan: Vec<_> = expected.iter().map(|(item, _)| (*item).clone()).collect();
        let head = self.head()?;
        let mut transaction = json!(DeliveryTransaction::new(head, plan.clone())?);
        transaction["state"] = json!(DeliveryTransactionState::ReceiptsPersisted);
        let decisions = expected
            .iter()
            .map(|(item, id)| ObservedDelivery::new(*id, (*item).clone()))
            .collect::<Result<Vec<_>>>()?;
        let recon = reconcile_deliveries(head, review_id, &plan, &decisions)?;
        let recorded = self.get("delivery-reconciliation.json")?;
        ensure!(
            self.get("delivery-transaction.json")? == &transaction
                && *recorded == json!(recon)
                && self.get("delivery-receipts.json")? == &recorded["receipts"],
            "missing or inconsistent persisted transaction"
        );
        if grouped {
            let listed = self.get("delivery-pending-review-comments.json")?;
            for row in listed.as_array().context("listed comments missing")? {
                ensure!(
                    row["in_reply_to_id"].is_null()
                        && (row.get("pull_request_review_id").is_none()
                            || json_identifier(row, "pull_request_review_id", "pending comment")?
                                == review_id),
                    "pending comment from another review"
                );
            }
            let observed = observed_deliveries(listed, &plan, head)?;
            ensure!(
                reconcile_deliveries(head, review_id, &plan, &observed)? == recon,
                "pending comments differ from receipts"
            );
        }
        Ok(())
    }

    fn grouped(
        &self,
        receipt: &Value,
        pending: &[Confirmed<'_>],
        payload: &GitHubReviewPostPayload,
        plan: &[PlannedDelivery],
        body: &str,
    ) -> Result<()> {
        let head = self.head()?;
        let response = &receipt["response"];
        let id = json_identifier(response, "id", "submitted review")?;
        let created = self.get("pending-review-stdout.json")?;
        let selected: Vec<_> = payload
            .comments
            .iter()
            .zip(plan)
            .filter(|(_, p)| pending.iter().any(|(item, _)| item == p))
            .map(|(c, _)| c)
            .collect();
        let mut submitted = response.clone();
        submitted
            .as_object_mut()
            .context("missing post response")?
            .remove("delivery_confirmation");
        ensure!(
            matches!(response["state"].as_str(), Some("COMMENTED" | "commented"))
                && response.get("commit_id").is_none_or(|cid| cid == head)
                && response.get("body").is_none_or(|value| value == body)
                && receipt["post_stdout_written"] == true
                && receipt["post_stderr_written"] == true
                && self.get("post-stdout.json")? == &submitted
                && json_identifier(created, "id", "pending review")? == id
                && created.get("commit_id").is_none_or(|cid| cid == head)
                && created
                    .get("state")
                    .is_none_or(|s| s == "PENDING" || s == "pending")
                && self.get("delivery-pending-review-payload.json")?
                    == &json!({"commit_id":head, "body":payload.body, "comments":selected})
                && self.get("delivery-submit-review-payload.json")?
                    == &json!({"event":"COMMENT","body":body}),
            "review was not submitted as planned"
        );
        self.transaction(pending, &id, true)
    }

    fn merge_binding(&self, review: &GitHubReview) -> Result<()> {
        let (base, head, reviewed) = self.identity.merge_delivery_sides()?;
        let link = self.get("delivery-revision-binding.json")?;
        ensure!(
            link["schema"] == "ub-review.delivery_revision_binding.v1"
                && link["publication_head"] == head.commit_oid()
                && &link["admission"] == self.get("admission")?,
            "wrong merge binding"
        );
        for (name, object) in [
            ("merge_object", reviewed),
            ("base_object", base),
            ("head_object", head),
        ] {
            ensure!(
                link[name]["sha"] == object.commit_oid()
                    && link[name]["tree"]["sha"] == object.tree_oid(),
                "wrong delivery object"
            );
        }
        let parents = link["merge_object"]["parents"]
            .as_array()
            .context("missing merge parents")?;
        let anchors = link["anchors"]
            .as_array()
            .context("missing merge anchors")?;
        let paths: BTreeSet<_> = review.comments.iter().map(|c| c.path.as_str()).collect();
        ensure!(
            parents.len() == 2
                && parents[0]["sha"] == base.commit_oid()
                && parents[1]["sha"] == head.commit_oid()
                && review.comments.iter().all(|c| c.side == "RIGHT")
                && paths.len() == anchors.len(),
            "wrong delivery parents or anchors"
        );
        for (path, row) in paths.iter().zip(anchors) {
            ensure!(row["path"] == *path, "wrong delivery anchor");
            let sha = row["blob"].as_str().context("missing anchor blob")?;
            CommitTree::new("anchor blob", sha, sha)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_plan_requires_one_explicit_public_surface_and_exact_reply_parent() -> Result<()> {
        let head = "a".repeat(40);
        let review: GitHubReview = serde_json::from_value(json!({
            "event":"COMMENT", "body":"Check the boundary.",
            "comments":[{"path":"src/lib.rs","line":2,"side":"RIGHT","body":"Preserve the zero case."}]
        }))?;
        let public = json!({"claim_id":"claim-1","head_sha":head,"delivery":"inline-candidate",
            "planned_action":"inline","planned_thread_id":null,"path":"src/lib.rs","anchor":2});
        let plan = |items| current_plan(&review, &head, &json!({"topics":items}));
        let mut private = public.clone();
        private["delivery"] = json!("private");
        let accepted = plan(vec![public.clone(), private.clone()])?;
        assert_eq!(accepted.len(), 1);
        assert_eq!(accepted[0].action(), DeliveryAction::Inline);
        assert_eq!(accepted[0].source_thread_id(), None);
        assert!(plan(vec![private]).is_err());
        let mut wrong = public.clone();
        wrong["planned_thread_id"] = json!("9512");
        assert!(plan(vec![wrong.clone()]).is_err());
        wrong["planned_action"] = json!("reply");
        let reply = plan(vec![wrong.clone()])?;
        assert_eq!(reply[0].source_thread_id(), Some("9512"));
        for value in [json!(null), json!("0"), json!(9512), json!("01")] {
            wrong["planned_thread_id"] = value;
            assert!(plan(vec![wrong.clone()]).is_err());
        }
        let mut other = public.clone();
        other["planned_action"] = json!("suppress");
        assert!(plan(vec![other.clone(), public.clone()]).is_err());
        other["planned_action"] = json!("inline");
        assert!(plan(vec![other.clone(), public]).is_err());
        other.as_object_mut().context("topic")?.remove("delivery");
        assert!(plan(vec![other]).is_err());
        Ok(())
    }
}
