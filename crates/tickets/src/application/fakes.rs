use std::collections::HashMap;
use std::sync::Mutex;

use futures::future::BoxFuture;

use super::ports::{TicketError, TicketSearch};
use crate::domain::{Ticket, TicketKey, TicketSummary};

pub struct FakeSearch {
    pub listed: Result<Vec<TicketSummary>, TicketError>,
    pub children: Result<Vec<TicketSummary>, TicketError>,
    pub tickets: HashMap<String, Result<Ticket, TicketError>>,
    pub requested: Mutex<Vec<(String, u32)>>,
}

impl FakeSearch {
    pub fn new(listed: Vec<TicketSummary>, children: Vec<TicketSummary>) -> Self {
        Self { listed: Ok(listed), children: Ok(children), tickets: HashMap::new(), requested: Mutex::new(Vec::new()) }
    }

    pub fn with_ticket(mut self, key: &str, ticket: Result<Ticket, TicketError>) -> Self {
        self.tickets.insert(key.to_string(), ticket);
        self
    }
}

impl TicketSearch for FakeSearch {
    fn search<'a>(&'a self, jql: &'a str, max_results: u32) -> BoxFuture<'a, Result<Vec<TicketSummary>, TicketError>> {
        self.requested.lock().unwrap().push((jql.to_string(), max_results));
        let result = if jql.starts_with("parent") { self.children.clone() } else { self.listed.clone() };
        Box::pin(async move { result })
    }

    fn load<'a>(&'a self, key: &'a TicketKey) -> BoxFuture<'a, Result<Ticket, TicketError>> {
        let result =
            self.tickets.get(key.as_str()).cloned().unwrap_or_else(|| Err(TicketError::NotFound(key.to_string())));
        Box::pin(async move { result })
    }
}
