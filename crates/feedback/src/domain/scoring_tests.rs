use super::*;

fn events(kind: &str, verdicts: &[Verdict]) -> Vec<KindEvent> {
    verdicts.iter().map(|v| KindEvent { kind: kind.into(), verdict: *v }).collect()
}

fn dismissed(n: usize) -> Vec<Verdict> {
    vec![Verdict::Dismissed; n]
}

fn judged(accepted: usize, dismissals: usize) -> Vec<Verdict> {
    [vec![Verdict::Accepted; accepted], dismissed(dismissals)].concat()
}

#[test]
fn precision_is_the_smoothed_share_of_confirmations() {
    for ((accepted, dismissed), expected) in
        [((0, 0), 50), ((1, 0), 67), ((0, 1), 33), ((5, 5), 50), ((10, 0), 92), ((0, 10), 8), ((u32::MAX, 0), 100)]
    {
        assert_eq!(precision(accepted, dismissed), expected, "{accepted} confirmed, {dismissed} dismissed");
    }
}

#[test]
fn the_order_of_judgments_changes_nothing() {
    for (accepted, dismissals) in [(5, 5), (2, 8), (1, 9)] {
        let confirmed_first = judged(accepted, dismissals);
        let dismissed_first: Vec<_> = confirmed_first.iter().rev().copied().collect();
        assert_eq!(
            score_kinds(&events("llm/performance", &confirmed_first)),
            score_kinds(&events("llm/performance", &dismissed_first))
        );
    }
}

#[test]
fn inactive_below_min_judgments_has_no_cap() {
    let scores = score_kinds(&events("llm/performance", &dismissed(9)));
    assert_eq!(scores.len(), 1);
    assert_eq!(scores[0].score, 9);
    assert_eq!(scores[0].judgments, 9);
    assert!(!scores[0].active);
    assert_eq!(scores[0].cap, None);
}

#[test]
fn caps_by_thresholds_when_active() {
    for ((accepted, dismissals), expected) in [
        ((0, 10), (8, Some(SeverityCap::Minor))),
        ((1, 9), (17, Some(SeverityCap::Minor))),
        ((2, 8), (25, Some(SeverityCap::Major))),
        ((3, 7), (33, None)),
        ((5, 5), (50, None)),
    ] {
        let scores = score_kinds(&events("llm/performance", &judged(accepted, dismissals)));
        assert_eq!((scores[0].score, scores[0].cap), expected, "{accepted} confirmed, {dismissals} dismissed");
        assert!(scores[0].active);
    }
}

#[test]
fn boundary_scores_around_major_and_none() {
    assert_eq!(cap_for("llm/x", 30, true), Some(SeverityCap::Major));
    assert_eq!(cap_for("llm/x", 31, true), None);
    assert_eq!(cap_for("llm/x", 20, true), Some(SeverityCap::Minor));
    assert_eq!(cap_for("llm/x", 21, true), Some(SeverityCap::Major));
    assert_eq!(cap_for("llm/x", 10, false), None);
}

#[test]
fn security_is_scored_but_never_capped() {
    let scores = score_kinds(&events("llm/security", &dismissed(15)));
    assert_eq!((scores[0].score, scores[0].active, scores[0].cap), (6, true, None));
    assert_eq!(cap_for("tool:gitleaks/security", 10, true), None);
}

#[test]
fn groups_kinds_separately_sorted() {
    let mut all = events("llm/style", &dismissed(2));
    all.extend(events("llm/bug", &[Verdict::Accepted]));
    let scores = score_kinds(&all);
    assert_eq!(scores.iter().map(|s| s.kind.as_str()).collect::<Vec<_>>(), ["llm/bug", "llm/style"]);
    assert_eq!(scores[1].score, 25);
}

#[test]
fn category_extraction() {
    assert_eq!(category_of("llm/security"), "security");
    assert_eq!(category_of("nokind"), "nokind");
}
