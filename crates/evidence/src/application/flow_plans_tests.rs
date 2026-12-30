use std::collections::VecDeque;
use std::sync::Mutex;

use chrono::TimeZone;
use futures::future::BoxFuture;

use super::*;
use crate::domain::flow::{Action, Flow, Step};
use crate::domain::flow_fixtures::valid_flow;
use crate::domain::flow_plan::{FlowPlanError, PlanStatus};

const SHOP: &str = "SHOP-12";

fn ticket() -> TicketKey {
    TicketKey::parse(SHOP).unwrap()
}

fn sub(key: &str, criteria: &[&str]) -> AcPart {
    AcPart {
        label: PartLabel::parse(key).unwrap(),
        title: format!("{key} title"),
        description: String::new(),
        criteria: criteria.iter().map(|c| c.to_string()).collect(),
        problem: None,
    }
}

fn e2e(criteria: &[&str]) -> AcPart {
    AcPart {
        label: PartLabel::E2e,
        title: "Story title".into(),
        description: String::new(),
        criteria: criteria.iter().map(|c| c.to_string()).collect(),
        problem: None,
    }
}

fn empty_flow() -> Flow {
    Flow {
        title: " ".into(),
        steps: vec![Step {
            id: "x".into(),
            title: "x".into(),
            risk: Default::default(),
            action: Action::OpenPage { path: "/".into() },
        }],
    }
}

struct FakeTickets {
    parts: Mutex<Vec<AcPart>>,
}

impl FakeTickets {
    fn new(parts: Vec<AcPart>) -> Arc<Self> {
        Arc::new(Self { parts: Mutex::new(parts) })
    }

    fn change(&self, parts: Vec<AcPart>) {
        *self.parts.lock().unwrap() = parts;
    }
}

impl TicketAcSource for FakeTickets {
    fn parts<'a>(&'a self, _: &'a TicketKey) -> BoxFuture<'a, Result<Vec<AcPart>, EvidenceError>> {
        Box::pin(async move { Ok(self.parts.lock().unwrap().clone()) })
    }
}

#[derive(Default)]
struct FakeGenerator {
    replies: Mutex<VecDeque<Result<Flow, EvidenceError>>>,
    requests: Mutex<Vec<FlowRequest>>,
}

impl FakeGenerator {
    fn replying(replies: Vec<Result<Flow, EvidenceError>>) -> Arc<Self> {
        Arc::new(Self { replies: Mutex::new(replies.into()), requests: Mutex::default() })
    }
}

impl FlowGenerator for FakeGenerator {
    fn generate<'a>(&'a self, request: &'a FlowRequest) -> BoxFuture<'a, Result<Flow, EvidenceError>> {
        Box::pin(async move {
            self.requests.lock().unwrap().push(request.clone());
            self.replies
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| Err(EvidenceError::Generation("no reply".into())))
        })
    }
}

#[derive(Default)]
struct MemoryPlans {
    plans: Mutex<Vec<FlowPlan>>,
}

impl FlowPlanStore for MemoryPlans {
    fn list(&self, ticket: &TicketKey) -> Result<Vec<FlowPlan>, EvidenceError> {
        Ok(self.plans.lock().unwrap().iter().filter(|plan| &plan.ticket == ticket).cloned().collect())
    }

    fn get(&self, ticket: &TicketKey, part: &PartLabel) -> Result<Option<FlowPlan>, EvidenceError> {
        Ok(self.plans.lock().unwrap().iter().find(|plan| &plan.ticket == ticket && &plan.part == part).cloned())
    }

    fn save(&self, plan: &FlowPlan) -> Result<(), EvidenceError> {
        let mut plans = self.plans.lock().unwrap();
        plans.retain(|stored| !(stored.ticket == plan.ticket && stored.part == plan.part));
        plans.push(plan.clone());
        Ok(())
    }
}

fn fixed_clock(minute: u32) -> Clock {
    let now = Utc.with_ymd_and_hms(2026, 12, 22, 9, minute, 0).unwrap();
    Arc::new(move || now)
}

struct Harness {
    tickets: Arc<FakeTickets>,
    generator: Arc<FakeGenerator>,
    store: Arc<MemoryPlans>,
    plans: Arc<FlowPlans>,
}

fn harness(parts: Vec<AcPart>, replies: Vec<Result<Flow, EvidenceError>>) -> Harness {
    let tickets = FakeTickets::new(parts);
    let generator = FakeGenerator::replying(replies);
    let store = Arc::new(MemoryPlans::default());
    let plans = FlowPlans::new(tickets.clone(), generator.clone(), store.clone()).with_clock(fixed_clock(0));
    Harness { tickets, generator, store, plans: Arc::new(plans) }
}

fn label(raw: &str) -> PartLabel {
    PartLabel::parse(raw).unwrap()
}

#[tokio::test]
async fn generate_stores_one_draft_per_part_in_plan_order() {
    let h = harness(
        vec![sub("SHOP-13", &["Buy works"]), e2e(&["Buy works", "Stock drops"])],
        vec![Ok(valid_flow()), Ok(valid_flow())],
    );

    let report = h.plans.generate(&ticket()).await.unwrap();

    assert!(report.failures.is_empty());
    let states: Vec<(PartLabel, PlanState)> = report.parts.iter().map(|view| (view.part.clone(), view.state)).collect();
    assert_eq!(states, vec![(label("SHOP-13"), PlanState::Draft), (PartLabel::E2e, PlanState::Draft)]);
    assert_eq!(report.parts[0].criteria, vec!["Buy works"]);
    assert_eq!(report.parts[1].criteria, vec!["Buy works", "Stock drops"]);
    let requests = h.generator.requests.lock().unwrap();
    assert_eq!(requests[1].criteria, vec!["Buy works", "Stock drops"]);
    assert_eq!(requests[1].title, "Story title");
    assert_eq!(h.store.plans.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn an_invalid_generated_flow_is_a_part_failure_and_is_not_stored() {
    let h = harness(vec![sub("SHOP-13", &["AC"]), e2e(&["AC"])], vec![Ok(empty_flow()), Ok(valid_flow())]);

    let report = h.plans.generate(&ticket()).await.unwrap();

    assert_eq!(report.failures.len(), 1);
    assert_eq!(report.failures[0].part, label("SHOP-13"));
    assert!(report.failures[0].message.contains("title must be"), "{}", report.failures[0].message);
    assert_eq!(report.parts[0].state, PlanState::Missing);
    assert_eq!(report.parts[1].state, PlanState::Draft);
}

#[tokio::test]
async fn a_generator_error_is_a_part_failure() {
    let h = harness(vec![e2e(&["AC"])], vec![Err(EvidenceError::Generation("model down".into()))]);

    let report = h.plans.generate(&ticket()).await.unwrap();

    assert_eq!(
        report.failures,
        vec![PartFailure { part: PartLabel::E2e, message: "flow generation failed: model down".into() }]
    );
    assert!(h.store.plans.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_part_without_criteria_or_with_a_load_problem_is_not_generated() {
    let broken = AcPart { problem: Some("the subtask could not be loaded".into()), ..sub("SHOP-13", &["AC"]) };
    let h = harness(vec![broken, e2e(&[])], vec![]);

    let report = h.plans.generate(&ticket()).await.unwrap();

    assert_eq!(report.failures.len(), 2);
    assert_eq!(report.failures[0].message, "the subtask could not be loaded");
    assert_eq!(report.failures[1].message, NO_CRITERIA);
    assert!(h.generator.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn update_draft_keeps_the_draft_and_rejects_an_invalid_flow() {
    let h = harness(vec![e2e(&["AC"])], vec![Ok(valid_flow())]);
    h.plans.generate(&ticket()).await.unwrap();
    let mut edited = valid_flow();
    edited.title = "Renamed".into();

    let saved = h.plans.update_draft(&ticket(), &PartLabel::E2e, &valid_flow(), edited.clone()).unwrap();

    assert_eq!(saved.status, PlanStatus::Draft);
    assert_eq!(saved.flow, edited);
    let rejected = h.plans.update_draft(&ticket(), &PartLabel::E2e, &valid_flow(), empty_flow()).unwrap_err();
    assert!(matches!(rejected, EvidenceError::InvalidFlow(_)), "{rejected:?}");
}

#[tokio::test]
async fn update_draft_for_a_part_without_a_flow_is_not_found() {
    let h = harness(vec![e2e(&["AC"])], vec![]);

    let error = h.plans.update_draft(&ticket(), &PartLabel::E2e, &valid_flow(), valid_flow()).unwrap_err();

    assert_eq!(error, EvidenceError::FlowNotFound);
}

#[tokio::test]
async fn approve_marks_the_flow_approved_when_the_criteria_are_unchanged() {
    let h = harness(vec![e2e(&["AC"])], vec![Ok(valid_flow())]);
    h.plans.generate(&ticket()).await.unwrap();

    let approved = h.plans.approve(&ticket(), &PartLabel::E2e, &valid_flow()).await.unwrap();

    assert_eq!(approved.status, PlanStatus::Approved);
    assert_eq!(approved.approved_at, Some(fixed_clock(0)()));
}

#[tokio::test]
async fn approve_is_refused_after_the_criteria_changed_on_the_ticket() {
    let h = harness(vec![e2e(&["AC v1"])], vec![Ok(valid_flow())]);
    h.plans.generate(&ticket()).await.unwrap();
    h.tickets.change(vec![e2e(&["AC v2"])]);

    let error = h.plans.approve(&ticket(), &PartLabel::E2e, &valid_flow()).await.unwrap_err();

    assert_eq!(error, EvidenceError::FlowPlan(FlowPlanError::AcChanged));
}

#[tokio::test]
async fn approve_for_an_unknown_part_or_without_a_plan_is_not_found() {
    let h = harness(vec![e2e(&["AC"])], vec![]);

    let no_plan = h.plans.approve(&ticket(), &PartLabel::E2e, &valid_flow()).await.unwrap_err();
    let unknown = h.plans.approve(&ticket(), &label("SHOP-99"), &valid_flow()).await.unwrap_err();

    assert_eq!((no_plan, unknown), (EvidenceError::FlowNotFound, EvidenceError::FlowNotFound));
}

#[tokio::test]
async fn list_reports_missing_draft_approved_and_stale_parts() {
    let h = harness(vec![sub("SHOP-13", &["AC"]), e2e(&["AC"])], vec![Ok(valid_flow()), Ok(valid_flow())]);
    h.plans.generate(&ticket()).await.unwrap();
    h.plans.approve(&ticket(), &PartLabel::E2e, &valid_flow()).await.unwrap();
    h.tickets.change(vec![sub("SHOP-13", &["AC v2"]), e2e(&["AC"])]);

    let views = h.plans.list(&ticket()).await.unwrap();

    let states: Vec<PlanState> = views.iter().map(|view| view.state).collect();
    assert_eq!(states, vec![PlanState::Draft, PlanState::Approved]);
    h.tickets.change(vec![sub("SHOP-13", &["AC"]), e2e(&["AC v2"]), sub("SHOP-14", &["AC"])]);
    let views = h.plans.list(&ticket()).await.unwrap();
    let states: Vec<PlanState> = views.iter().map(|view| view.state).collect();
    assert_eq!(states, vec![PlanState::Draft, PlanState::Stale, PlanState::Missing]);
}

#[tokio::test]
async fn editing_an_approved_flow_needs_approval_again() {
    let h = harness(vec![e2e(&["AC"])], vec![Ok(valid_flow())]);
    h.plans.generate(&ticket()).await.unwrap();
    h.plans.approve(&ticket(), &PartLabel::E2e, &valid_flow()).await.unwrap();
    let mut edited = valid_flow();
    edited.title = "Renamed".into();

    let saved = h.plans.update_draft(&ticket(), &PartLabel::E2e, &valid_flow(), edited).unwrap();

    assert_eq!(saved.status, PlanStatus::Draft);
    let listed = h.plans.list(&ticket()).await.unwrap();
    assert_eq!(listed[0].state, PlanState::Draft);
}

#[tokio::test]
async fn approved_flows_lists_every_part_in_plan_order_with_only_usable_flows() {
    let h = harness(
        vec![sub("SHOP-13", &["AC"]), sub("SHOP-14", &["AC"]), e2e(&["AC"])],
        vec![Ok(valid_flow()), Ok(valid_flow()), Ok(valid_flow())],
    );
    h.plans.generate(&ticket()).await.unwrap();
    h.plans.approve(&ticket(), &label("SHOP-13"), &valid_flow()).await.unwrap();
    h.plans.approve(&ticket(), &PartLabel::E2e, &valid_flow()).await.unwrap();
    h.tickets.change(vec![sub("SHOP-13", &["AC"]), sub("SHOP-14", &["AC"]), e2e(&["AC changed"])]);

    let plans = h.plans.clone();
    let parts = plans.approved_flows(&ticket()).await.unwrap();

    let labels: Vec<PartLabel> = parts.iter().map(|part| part.label.clone()).collect();
    assert_eq!(labels, vec![label("SHOP-13"), label("SHOP-14"), PartLabel::E2e]);
    assert_eq!(parts[0].flow, Some(valid_flow()));
    assert_eq!(parts[1].flow, None);
    assert_eq!(parts[2].flow, None);
}

#[tokio::test]
async fn approved_flows_is_empty_when_the_ticket_has_no_testable_parts() {
    let h = harness(vec![], vec![]);

    let plans = h.plans.clone();
    let parts = plans.approved_flows(&ticket()).await.unwrap();

    assert!(parts.is_empty());
}

#[tokio::test]
async fn a_flow_changed_elsewhere_is_neither_overwritten_nor_approved() {
    let h = harness(vec![e2e(&["AC"])], vec![Ok(valid_flow())]);
    h.plans.generate(&ticket()).await.unwrap();
    let mut first_tab = valid_flow();
    first_tab.title = "First tab".into();
    let mut second_tab = valid_flow();
    second_tab.title = "Second tab".into();
    h.plans.update_draft(&ticket(), &PartLabel::E2e, &valid_flow(), first_tab.clone()).unwrap();

    let overwrite = h.plans.update_draft(&ticket(), &PartLabel::E2e, &valid_flow(), second_tab).unwrap_err();
    let approval = h.plans.approve(&ticket(), &PartLabel::E2e, &valid_flow()).await.unwrap_err();

    assert_eq!((overwrite, approval), (EvidenceError::FlowChanged, EvidenceError::FlowChanged));
    let listed = h.plans.list(&ticket()).await.unwrap();
    assert_eq!(listed[0].plan.as_ref().unwrap().flow, first_tab);
}
