use chrono::TimeZone;

use super::*;
use crate::domain::flow_fixtures::valid_flow;

fn at(minute: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 22, 9, minute, 0).unwrap()
}

fn draft(hash: &str) -> FlowPlan {
    let ticket = TicketKey::parse("SHOP-12").unwrap();
    FlowPlan::draft(ticket, PartLabel::E2e, valid_flow(), hash.to_string(), at(0))
}

fn edited_flow() -> Flow {
    let mut flow = valid_flow();
    flow.title = "Another title".into();
    flow
}

#[test]
fn hash_ignores_surrounding_spaces_and_blank_lines() {
    let plain = ac_hash("Login works\nWrong password shows an error");
    let padded = ac_hash("  Login works  \n\n\t\nWrong password shows an error\n\n");
    assert_eq!(plain, padded);
    assert_eq!(plain.len(), 64);
}

#[test]
fn hash_changes_when_the_criteria_text_changes() {
    assert_ne!(ac_hash("Login works"), ac_hash("Login fails"));
    assert_ne!(ac_hash("a\nb"), ac_hash("ab"));
}

#[test]
fn a_draft_is_not_usable_until_approved() {
    let hash = ac_hash("AC");
    let plan = draft(&hash);

    assert_eq!(plan.state(&hash), PlanState::Draft);
    assert!(plan.usable_flow(&hash).is_none());
}

#[test]
fn approval_is_refused_when_the_criteria_changed() {
    let plan = draft(&ac_hash("AC v1"));

    let error = plan.approve(&ac_hash("AC v2"), at(5)).unwrap_err();

    assert_eq!(error, FlowPlanError::AcChanged);
}

#[test]
fn an_approved_flow_is_usable_only_while_the_criteria_match() {
    let hash = ac_hash("AC v1");
    let approved = draft(&hash).approve(&hash, at(5)).unwrap();

    assert_eq!(approved.status, PlanStatus::Approved);
    assert_eq!(approved.approved_at, Some(at(5)));
    assert_eq!(approved.state(&hash), PlanState::Approved);
    assert_eq!(approved.usable_flow(&hash), Some(&valid_flow()));

    let changed = ac_hash("AC v2");
    assert_eq!(approved.state(&changed), PlanState::Stale);
    assert!(approved.usable_flow(&changed).is_none());
}

#[test]
fn editing_an_approved_flow_turns_it_back_to_draft() {
    let hash = ac_hash("AC");
    let approved = draft(&hash).approve(&hash, at(5)).unwrap();

    let edited = approved.edited(edited_flow());

    assert_eq!(edited.status, PlanStatus::Draft);
    assert_eq!(edited.approved_at, None);
    assert_eq!(edited.flow, edited_flow());
    assert_eq!(edited.state(&hash), PlanState::Draft);
}

#[test]
fn editing_a_draft_keeps_it_a_draft_with_its_generation_time() {
    let hash = ac_hash("AC");

    let edited = draft(&hash).edited(edited_flow());

    assert_eq!(edited.status, PlanStatus::Draft);
    assert_eq!(edited.generated_at, at(0));
    assert_eq!(edited.ac_hash, hash);
}

#[test]
fn status_round_trips_through_its_text_form() {
    for status in [PlanStatus::Draft, PlanStatus::Approved] {
        assert_eq!(PlanStatus::parse(status.as_str()), Some(status));
    }
    assert_eq!(PlanStatus::parse("done"), None);
}
