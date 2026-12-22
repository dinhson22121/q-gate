use std::path::Path;
use std::sync::{Mutex, MutexGuard};

use chrono::{DateTime, SecondsFormat, Utc};
use rusqlite::{Connection, OptionalExtension, Row, params};

use super::sqlite::{open_database, storage};
use crate::application::{EvidenceError, FlowPlanStore};
use crate::domain::flow::Flow;
use crate::domain::flow_plan::{FlowPlan, PlanStatus};
use crate::domain::run::{PartLabel, TicketKey};

const COLUMNS: &str = "ticket, part, flow, ac_hash, status, generated_at, approved_at";

type PlanRow = (String, String, String, String, String, String, Option<String>);

pub struct SqliteFlowPlanStore {
    conn: Mutex<Connection>,
}

impl SqliteFlowPlanStore {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, EvidenceError> {
        Ok(Self { conn: Mutex::new(open_database(path.as_ref())?) })
    }

    fn lock(&self) -> Result<MutexGuard<'_, Connection>, EvidenceError> {
        self.conn.lock().map_err(|_| storage("database lock poisoned"))
    }
}

fn read_row(row: &Row<'_>) -> rusqlite::Result<PlanRow> {
    Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?, row.get(6)?))
}

fn corrupt(ticket: &str, part: &str, detail: impl std::fmt::Display) -> EvidenceError {
    storage(format!("corrupt flow plan {ticket} {part}: {detail}"))
}

fn parse_time(ticket: &str, part: &str, raw: &str) -> Result<DateTime<Utc>, EvidenceError> {
    DateTime::parse_from_rfc3339(raw).map(|time| time.with_timezone(&Utc)).map_err(|err| corrupt(ticket, part, err))
}

fn to_plan(row: PlanRow) -> Result<FlowPlan, EvidenceError> {
    let (ticket, part, flow, ac_hash, status, generated_at, approved_at) = row;
    Ok(FlowPlan {
        ticket: TicketKey::parse(&ticket).map_err(|err| corrupt(&ticket, &part, err))?,
        part: PartLabel::parse(&part).map_err(|err| corrupt(&ticket, &part, err))?,
        flow: serde_json::from_str::<Flow>(&flow).map_err(|err| corrupt(&ticket, &part, err))?,
        ac_hash,
        status: PlanStatus::parse(&status)
            .ok_or_else(|| corrupt(&ticket, &part, format!("unknown status '{status}'")))?,
        generated_at: parse_time(&ticket, &part, &generated_at)?,
        approved_at: approved_at.as_deref().map(|raw| parse_time(&ticket, &part, raw)).transpose()?,
    })
}

fn time_text(time: DateTime<Utc>) -> String {
    time.to_rfc3339_opts(SecondsFormat::Secs, true)
}

impl FlowPlanStore for SqliteFlowPlanStore {
    fn list(&self, ticket: &TicketKey) -> Result<Vec<FlowPlan>, EvidenceError> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(&format!("SELECT {COLUMNS} FROM evidence_flow_plans WHERE ticket = ?1 ORDER BY rowid"))
            .map_err(storage)?;
        let rows = stmt
            .query_map([ticket.as_str()], read_row)
            .map_err(storage)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(storage)?;
        rows.into_iter().map(to_plan).collect()
    }

    fn get(&self, ticket: &TicketKey, part: &PartLabel) -> Result<Option<FlowPlan>, EvidenceError> {
        let conn = self.lock()?;
        let row = conn
            .query_row(
                &format!("SELECT {COLUMNS} FROM evidence_flow_plans WHERE ticket = ?1 AND part = ?2"),
                params![ticket.as_str(), part.dir_name()],
                read_row,
            )
            .optional()
            .map_err(storage)?;
        row.map(to_plan).transpose()
    }

    fn save(&self, plan: &FlowPlan) -> Result<(), EvidenceError> {
        let conn = self.lock()?;
        let flow = serde_json::to_string(&plan.flow).map_err(storage)?;
        conn.execute(
            "INSERT INTO evidence_flow_plans (ticket, part, flow, ac_hash, status, generated_at, approved_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT (ticket, part) DO UPDATE SET
                 flow = excluded.flow, ac_hash = excluded.ac_hash, status = excluded.status,
                 generated_at = excluded.generated_at, approved_at = excluded.approved_at",
            params![
                plan.ticket.as_str(),
                plan.part.dir_name(),
                flow,
                plan.ac_hash,
                plan.status.as_str(),
                time_text(plan.generated_at),
                plan.approved_at.map(time_text),
            ],
        )
        .map_err(storage)?;
        Ok(())
    }
}

#[cfg(test)]
#[path = "sqlite_flows_tests.rs"]
mod tests;
