use std::sync::Mutex;

use futures::future::BoxFuture;
use qgate_tickets::application::TicketSearch;
use qgate_tickets::domain::{Ticket, TicketKey as JiraTicketKey, TicketSummary};
use serde_json::json;

use super::*;

struct FakeSearch {
    children: Vec<TicketSummary>,
    tickets: Vec<(String, Result<Ticket, TicketError>)>,
    loads: Mutex<Vec<String>>,
}

impl FakeSearch {
    fn new(children: Vec<TicketSummary>, tickets: Vec<(&str, Result<Ticket, TicketError>)>) -> Arc<Self> {
        let tickets = tickets.into_iter().map(|(key, ticket)| (key.to_string(), ticket)).collect();
        Arc::new(Self { children, tickets, loads: Mutex::default() })
    }
}

impl TicketSearch for FakeSearch {
    fn search<'a>(&'a self, _: &'a str, _: u32) -> BoxFuture<'a, Result<Vec<TicketSummary>, TicketError>> {
        Box::pin(async move { Ok(self.children.clone()) })
    }

    fn load<'a>(&'a self, key: &'a JiraTicketKey) -> BoxFuture<'a, Result<Ticket, TicketError>> {
        Box::pin(async move {
            self.loads.lock().unwrap().push(key.to_string());
            let found = self.tickets.iter().find(|(known, _)| known == key.as_str());
            found.map_or_else(|| Err(TicketError::NotFound(key.to_string())), |(_, ticket)| ticket.clone())
        })
    }
}

fn ticket(key: &str, issue_type: &str, criteria: &[&str]) -> Ticket {
    serde_json::from_value(json!({
        "key": key,
        "title": format!("{key} title"),
        "description": format!("{key} description"),
        "criteria": criteria,
        "issue_type": issue_type,
    }))
    .unwrap()
}

fn summary(key: &str) -> TicketSummary {
    TicketSummary {
        key: JiraTicketKey::parse(key).unwrap(),
        title: format!("{key} title"),
        issue_type: "Task".into(),
        status: Some("To Do".into()),
        done: false,
    }
}

fn source(search: Arc<FakeSearch>) -> TicketsAcSource {
    TicketsAcSource::new(move || Ok(PickTestable::new(search.clone(), vec!["SHOP".into()])))
}

fn key(raw: &str) -> TicketKey {
    TicketKey::parse(raw).unwrap()
}

#[tokio::test]
async fn sub_tasks_come_first_then_the_story_criteria_as_the_e2e_part() {
    let search = FakeSearch::new(
        vec![summary("SHOP-13")],
        vec![
            ("SHOP-12", Ok(ticket("SHOP-12", "Story", &["Buy works", "Stock drops"]))),
            ("SHOP-13", Ok(ticket("SHOP-13", "Task", &["Cart saves"]))),
        ],
    );

    let parts = source(search).parts(&key("SHOP-12")).await.unwrap();

    let labels: Vec<PartLabel> = parts.iter().map(|part| part.label.clone()).collect();
    assert_eq!(labels, vec![PartLabel::parse("SHOP-13").unwrap(), PartLabel::E2e]);
    assert_eq!(parts[0].criteria, vec!["Cart saves"]);
    assert_eq!(parts[1].criteria, vec!["Buy works", "Stock drops"]);
    assert_eq!(parts[1].title, "SHOP-12 title");
    assert_eq!(parts[0].description, "SHOP-13 description\n\nSHOP-12 description");
    assert_eq!(parts[1].description, "SHOP-12 description");
    assert_eq!(parts[1].problem, None);
}

#[tokio::test]
async fn a_sub_task_that_cannot_be_loaded_stays_in_the_plan_as_a_problem() {
    let search = FakeSearch::new(vec![summary("SHOP-13")], vec![("SHOP-12", Ok(ticket("SHOP-12", "Bug", &["AC"])))]);

    let parts = source(search).parts(&key("SHOP-12")).await.unwrap();

    assert_eq!(parts[0].label, PartLabel::parse("SHOP-13").unwrap());
    assert!(parts[0].problem.as_deref().unwrap().contains("SHOP-13"), "{parts:?}");
    assert!(parts[0].criteria.is_empty());
}

#[tokio::test]
async fn a_task_is_not_testable_and_the_lookup_fails() {
    let search = FakeSearch::new(vec![], vec![("SHOP-12", Ok(ticket("SHOP-12", "Task", &["AC"])))]);

    let error = source(search).parts(&key("SHOP-12")).await.unwrap_err();

    assert!(matches!(error, EvidenceError::Tickets(TicketError::NotTestable(_))), "{error:?}");
}

#[tokio::test]
async fn a_disabled_tracker_is_reported_as_a_configuration_problem() {
    let source = TicketsAcSource::new(|| Err(TicketError::Config("Jira is turned off in Settings".into())));

    let error = source.parts(&key("SHOP-12")).await.unwrap_err();

    assert_eq!(error, EvidenceError::Tickets(TicketError::Config("Jira is turned off in Settings".into())));
}

#[tokio::test]
async fn a_story_that_cannot_be_read_fails_the_whole_lookup() {
    let search = FakeSearch::new(vec![], vec![]);

    let error = source(search.clone()).parts(&key("SHOP-12")).await.unwrap_err();

    assert_eq!(error, EvidenceError::Tickets(TicketError::NotFound("SHOP-12".into())));
    assert_eq!(search.loads.lock().unwrap().as_slice(), ["SHOP-12"]);
}
