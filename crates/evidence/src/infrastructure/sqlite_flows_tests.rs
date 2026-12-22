use chrono::TimeZone;

use super::*;
use crate::domain::flow_fixtures::valid_flow;
use crate::domain::flow_plan::ac_hash;

fn at(minute: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 22, 9, minute, 0).unwrap()
}

fn ticket() -> TicketKey {
    TicketKey::parse("SHOP-12").unwrap()
}

fn draft(part: PartLabel) -> FlowPlan {
    FlowPlan::draft(ticket(), part, valid_flow(), ac_hash("AC"), at(1))
}

fn store(dir: &tempfile::TempDir) -> SqliteFlowPlanStore {
    SqliteFlowPlanStore::open(dir.path().join("data/qgate.db")).unwrap()
}

#[test]
fn saves_reads_and_replaces_a_plan_per_ticket_and_part() {
    let dir = tempfile::tempdir().unwrap();
    let store = store(&dir);
    let plan = draft(PartLabel::E2e);
    store.save(&plan).unwrap();
    assert_eq!(store.get(&ticket(), &PartLabel::E2e).unwrap(), Some(plan.clone()));

    let approved = plan.clone().approve(&ac_hash("AC"), at(2)).unwrap();
    store.save(&approved).unwrap();

    assert_eq!(store.get(&ticket(), &PartLabel::E2e).unwrap(), Some(approved));
    assert_eq!(store.list(&ticket()).unwrap().len(), 1);
}

#[test]
fn lists_only_the_plans_of_the_requested_ticket_in_insertion_order() {
    let dir = tempfile::tempdir().unwrap();
    let store = store(&dir);
    let sub = PartLabel::parse("SHOP-13").unwrap();
    store.save(&draft(sub.clone())).unwrap();
    store.save(&draft(PartLabel::E2e)).unwrap();
    let other = FlowPlan::draft(TicketKey::parse("OPS-1").unwrap(), PartLabel::E2e, valid_flow(), "h".into(), at(0));
    store.save(&other).unwrap();

    let listed = store.list(&ticket()).unwrap();

    let parts: Vec<PartLabel> = listed.into_iter().map(|plan| plan.part).collect();
    assert_eq!(parts, vec![sub, PartLabel::E2e]);
}

#[test]
fn missing_plans_read_as_none_and_empty_lists() {
    let dir = tempfile::tempdir().unwrap();
    let store = store(&dir);

    assert_eq!(store.get(&ticket(), &PartLabel::E2e).unwrap(), None);
    assert!(store.list(&ticket()).unwrap().is_empty());
}

#[test]
fn a_corrupt_stored_status_is_reported_not_guessed() {
    let dir = tempfile::tempdir().unwrap();
    let store = store(&dir);
    store.save(&draft(PartLabel::E2e)).unwrap();
    store.lock().unwrap().execute("UPDATE evidence_flow_plans SET status = 'done'", []).unwrap();

    let error = store.get(&ticket(), &PartLabel::E2e).unwrap_err();

    assert!(matches!(error, EvidenceError::Storage(ref detail) if detail.contains("unknown status")), "{error:?}");
}

#[test]
fn the_schema_survives_reopening_the_database() {
    let dir = tempfile::tempdir().unwrap();
    store(&dir).save(&draft(PartLabel::E2e)).unwrap();

    assert!(store(&dir).get(&ticket(), &PartLabel::E2e).unwrap().is_some());
}
