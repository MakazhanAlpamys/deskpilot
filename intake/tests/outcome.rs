use desksure::scenario::{Case, Decision, Expected, Scenario, verify};

fn scenario() -> Scenario {
    Scenario {
        policy: "Verify reference IDs.".into(),
        cases: vec![Case {
            id: "AP-77".into(),
            supplier: "Example supplier".into(),
            overview: "Old queue amount $84.".into(),
            evidence: "INV-V2: $42.00; RCV-12: delivered.".into(),
            expected: Expected {
                status: "Ready".into(),
                amount: "42.00".into(),
                note_contains: vec!["INV-V2".into(), "RCV-12".into()],
            },
        }],
    }
}

fn decision() -> Decision {
    Decision {
        case_id: "AP-77".into(),
        status: "Ready".into(),
        amount: "42.00".into(),
        note: "Accepted revised invoice [INV-V2, RCV-12]".into(),
    }
}

#[test]
fn verifies_the_recorded_decision() {
    let report = verify(&scenario(), &[decision()]);
    assert!(report.passed);
    assert_eq!(report.cases[0].case_id, "AP-77");
}

#[test]
fn rejects_stale_amount_missing_citation_and_duplicate_submission() {
    let mut stale = decision();
    stale.amount = "84.00".into();
    stale.note = "Accepted invoice [INV-V2-DRAFT]".into();
    let report = verify(&scenario(), &[stale, decision()]);
    assert!(!report.passed);
    assert_eq!(report.cases[0].issues.len(), 3);
    assert_eq!(report.issues.len(), 1);
}
