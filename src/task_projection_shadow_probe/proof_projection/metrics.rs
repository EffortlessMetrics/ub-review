//! Compare the optional review metrics projection with receipt durations, not task process time.

use serde::{Deserialize, de::IgnoredAny};

use super::{super::strict_json, PacketError, PacketInput, Summary};

const METRICS: &str = "review/metrics.json";

#[derive(Deserialize)]
struct Metrics<T> {
    run: Run<T>,
}

#[derive(Deserialize)]
struct Run<T> {
    proof_command_duration_ms_sum: Option<T>,
}

pub(super) fn inspect(
    packet: &mut PacketInput,
    has_ledger_tasks: bool,
    summary: &mut Summary,
) -> Result<(), PacketError> {
    let Some(bytes) = packet
        .read(METRICS)
        .map_err(|_| PacketError::Input(METRICS))?
    else {
        return Ok(());
    };
    let Metrics {
        run: Run {
            proof_command_duration_ms_sum: present,
        },
    } = strict_json::decode::<Metrics<IgnoredAny>>(bytes)
        .map_err(|_| PacketError::InvalidProjection(METRICS))?;
    if !has_ledger_tasks || present.is_none() {
        return Ok(());
    }
    match serde_json::from_slice::<Metrics<u128>>(bytes) {
        Ok(metrics) => {
            if let (Some(measured), Some(receipts)) = (
                metrics.run.proof_command_duration_ms_sum,
                summary.duration_ms,
            ) && measured != receipts
            {
                Summary::record(
                    &mut summary.issues,
                    "proof_duration_projection_mismatch",
                    METRICS,
                    "",
                );
            }
        }
        Err(_) => Summary::record(&mut summary.issues, "invalid_metric_duration", METRICS, ""),
    }
    Ok(())
}

#[test]
fn metrics_duration_checks_only_present_bound_and_comparable_values() -> anyhow::Result<()> {
    use std::fs;

    let copy = tempfile::tempdir()?;
    fs::create_dir(copy.path().join("review"))?;
    let path = copy.path().join(METRICS);
    for (field, receipt, bound, issue) in [
        ("10", Some(10), true, None),
        (
            "11",
            Some(10),
            true,
            Some("proof_duration_projection_mismatch"),
        ),
        ("10", None, true, None),
        ("null", Some(10), true, None),
        ("true", Some(10), false, None),
        ("true", Some(10), true, Some("invalid_metric_duration")),
        ("-1", Some(10), true, Some("invalid_metric_duration")),
        ("1.0", Some(1), true, Some("invalid_metric_duration")),
        (
            "340282366920938463463374607431768211455",
            Some(u128::MAX),
            true,
            None,
        ),
        (
            "340282366920938463463374607431768211456",
            None,
            true,
            Some("invalid_metric_duration"),
        ),
    ] {
        fs::write(
            &path,
            format!(r#"{{"run":{{"proof_command_duration_ms_sum":{field}}}}}"#),
        )?;
        let mut packet = PacketInput::new(copy.path())?;
        let mut summary = Summary::new();
        summary.duration_ms = receipt;
        inspect(&mut packet, bound, &mut summary)
            .map_err(|err| anyhow::anyhow!("metrics control {field}: {err:?}"))?;
        assert_eq!(
            summary.issues.iter().map(|r| r.code).collect::<Vec<_>>(),
            issue.into_iter().collect::<Vec<_>>(),
            "{field}"
        );
        assert!(summary.observations.is_empty());
    }
    fs::write(
        &path,
        br#"{"run":{"proof_command_duration_ms_sum":10,"proof_command_duration_ms_sum":10}}"#,
    )?;
    assert!(matches!(
        inspect(
            &mut PacketInput::new(copy.path())?,
            true,
            &mut Summary::new()
        ),
        Err(PacketError::InvalidProjection(METRICS))
    ));
    fs::remove_file(path)?;
    inspect(
        &mut PacketInput::new(copy.path())?,
        true,
        &mut Summary::new(),
    )
    .map_err(|err| anyhow::anyhow!("optional metrics: {err:?}"))?;
    Ok(())
}
