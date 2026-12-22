use chrono::TimeZone;

use super::*;

fn at(minute: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 22, 9, minute, 0).unwrap()
}

fn key(raw: &str) -> TicketKey {
    TicketKey::parse(raw).unwrap()
}

fn labels(raw: &[&str]) -> Vec<PartLabel> {
    raw.iter().map(|label| PartLabel::parse(label).unwrap()).collect()
}

fn started(raw: &[&str]) -> EvidenceRun {
    EvidenceRun::start(key("SHOP-12"), " Staging ", labels(raw), "SHOP-12/x".into(), at(0)).unwrap()
}

fn outcomes(run: &EvidenceRun) -> Vec<Option<PartOutcome>> {
    run.parts().iter().map(|part| part.outcome).collect()
}

#[test]
fn ticket_keys_must_look_like_jira_keys() {
    for good in ["SHOP-12", " QES_2-7 ", "A1-0"] {
        assert!(TicketKey::parse(good).is_ok(), "{good}");
    }
    for bad in ["shop-12", "SHOP", "SHOP-", "-12", "SHOP-1a", "1SHOP-2", "SHOP-12-3", "../X-1", "SHOP-12345678901"] {
        assert_eq!(TicketKey::parse(bad), Err(RunError::InvalidKey(bad.trim().into())), "{bad}");
    }
    assert_eq!(key(" SHOP-12 ").to_string(), "SHOP-12");
}

#[test]
fn part_labels_are_a_sub_task_key_or_e2e() {
    assert_eq!(PartLabel::parse("e2e").unwrap(), PartLabel::E2e);
    assert_eq!(PartLabel::parse("SHOP-13").unwrap().dir_name(), "SHOP-13");
    assert_eq!(PartLabel::E2e.dir_name(), "E2E");
    assert!(PartLabel::parse("end to end").is_err());
    let json = serde_json::to_string(&labels(&["SHOP-13", "E2E"])).unwrap();
    assert_eq!(json, r#"["SHOP-13","E2E"]"#);
    assert_eq!(serde_json::from_str::<Vec<PartLabel>>(&json).unwrap(), labels(&["SHOP-13", "E2E"]));
    assert!(serde_json::from_str::<PartLabel>(r#""bad""#).is_err());
}

#[test]
fn a_run_starts_running_with_every_part_pending() {
    let run = started(&["SHOP-13", "E2E"]);
    assert_eq!((run.status(), run.environment(), run.finished_at()), (RunStatus::Running, "Staging", None));
    assert_eq!(outcomes(&run), [None, None]);
    assert!(run.should_continue());
    assert_eq!(run.clone().with_id(7).id(), 7);
    assert_eq!(run.clone().with_folder("F".into()).folder(), "F");
}

#[test]
fn starting_rejects_bad_input() {
    let start = |environment: &str, parts: Vec<PartLabel>| {
        EvidenceRun::start(key("SHOP-12"), environment, parts, String::new(), at(0)).unwrap_err()
    };
    assert_eq!(start(" ", labels(&["E2E"])), RunError::EmptyEnvironment);
    assert_eq!(start("dev", Vec::new()), RunError::PartCount);
    assert_eq!(start("dev", vec![PartLabel::E2e; MAX_PARTS + 1]), RunError::PartCount);
    assert_eq!(start("dev", labels(&["SHOP-13", "E2E", "SHOP-13"])), RunError::DuplicatePart("SHOP-13".into()));
}

#[test]
fn outcomes_are_recorded_once_per_part_and_never_after_finishing() {
    let run = started(&["SHOP-13", "E2E"]).with_outcome(0, PartOutcome::Passed).unwrap();
    assert_eq!(outcomes(&run), [Some(PartOutcome::Passed), None]);
    assert_eq!(run.clone().with_outcome(0, PartOutcome::Failed), Err(RunError::PartRecorded("SHOP-13".into())));
    assert_eq!(run.clone().with_outcome(2, PartOutcome::Passed), Err(RunError::UnknownPart(2)));

    let finished = run.finish(at(5)).unwrap();
    assert_eq!(finished.clone().with_outcome(1, PartOutcome::Passed), Err(RunError::Finished));
    assert_eq!(finished.clone().finish(at(6)), Err(RunError::Finished));
    assert!(!finished.should_continue());
}

#[test]
fn the_run_stops_after_a_failed_or_blocked_part() {
    for outcome in [PartOutcome::Failed, PartOutcome::Blocked] {
        let run = started(&["SHOP-13", "E2E"]).with_outcome(0, outcome).unwrap();
        assert!(!run.should_continue(), "{outcome:?}");
    }
}

#[test]
fn finishing_marks_pending_parts_not_run_and_sets_the_status() {
    let cases = [
        (vec![PartOutcome::Passed, PartOutcome::Passed], RunStatus::Passed),
        (vec![PartOutcome::Failed], RunStatus::Failed),
        (vec![PartOutcome::Passed, PartOutcome::Blocked], RunStatus::Blocked),
        (vec![PartOutcome::Passed], RunStatus::Blocked),
    ];
    for (recorded, status) in cases {
        let run = recorded
            .iter()
            .enumerate()
            .fold(started(&["SHOP-13", "E2E"]), |run, (index, outcome)| run.with_outcome(index, *outcome).unwrap());
        let finished = run.finish(at(9)).unwrap();
        assert_eq!(finished.status(), status, "{recorded:?}");
        assert_eq!(finished.finished_at(), Some(at(9)));
        assert!(outcomes(&finished).iter().all(Option::is_some));
        if recorded.len() == 1 {
            assert_eq!(finished.parts()[1].outcome, Some(PartOutcome::NotRun));
        }
    }
}

#[test]
fn a_restored_run_keeps_every_field() {
    let run = started(&["E2E"]).with_id(3).with_outcome(0, PartOutcome::Passed).unwrap();
    let restored = EvidenceRun::restore(RunRecord {
        id: run.id(),
        ticket: run.ticket().clone(),
        environment: run.environment().into(),
        folder: run.folder().into(),
        started_at: run.started_at(),
        finished_at: run.finished_at(),
        status: run.status(),
        parts: run.parts().to_vec(),
    });
    assert_eq!(restored, run);
    assert_eq!(RunStatus::parse(run.status().as_str()), Some(RunStatus::Running));
    assert_eq!(RunStatus::parse("done"), None);
}
