use std::collections::BTreeMap;

use super::model::{KindScore, SeverityCap, Verdict};

pub const MIN_JUDGMENTS: u32 = 10;
pub const MAJOR_AT: u8 = 30;
pub const MINOR_AT: u8 = 20;
const UNCAPPABLE_CATEGORY: &str = "security";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KindEvent {
    pub kind: String,
    pub verdict: Verdict,
}

pub fn category_of(kind: &str) -> &str {
    kind.rsplit_once('/').map_or(kind, |(_, category)| category)
}

pub fn cap_for(kind: &str, score: u8, active: bool) -> Option<SeverityCap> {
    if !active || category_of(kind) == UNCAPPABLE_CATEGORY {
        return None;
    }
    if score <= MINOR_AT {
        Some(SeverityCap::Minor)
    } else if score <= MAJOR_AT {
        Some(SeverityCap::Major)
    } else {
        None
    }
}

/// Percentage of confirmed judgments, with one virtual confirmation and one virtual dismissal so that a few judgments
/// do not give an extreme score.
pub fn precision(accepted: u32, dismissed: u32) -> u8 {
    let (confirmed, total) = (u64::from(accepted) + 1, u64::from(accepted) + u64::from(dismissed) + 2);
    ((confirmed * 100 + total / 2) / total) as u8
}

pub fn score_kinds(events: &[KindEvent]) -> Vec<KindScore> {
    let mut counts: BTreeMap<&str, (u32, u32)> = BTreeMap::new();
    for event in events {
        let (accepted, dismissed) = counts.entry(&event.kind).or_default();
        match event.verdict {
            Verdict::Accepted => *accepted += 1,
            Verdict::Dismissed => *dismissed += 1,
        }
    }
    counts
        .into_iter()
        .map(|(kind, (accepted, dismissed))| {
            let (score, judgments) = (precision(accepted, dismissed), accepted + dismissed);
            let active = judgments >= MIN_JUDGMENTS;
            KindScore { kind: kind.to_string(), score, judgments, active, cap: cap_for(kind, score, active) }
        })
        .collect()
}

#[cfg(test)]
#[path = "scoring_tests.rs"]
mod tests;
