use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{BufRead, BufReader, Read};
use std::path::Path;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Scenario {
    pub policy: String,
    pub cases: Vec<Case>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Case {
    pub id: String,
    pub supplier: String,
    pub overview: String,
    pub evidence: String,
    pub expected: Expected,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Expected {
    pub status: String,
    pub amount: String,
    pub note_contains: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Decision {
    pub case_id: String,
    pub status: String,
    pub amount: String,
    pub note: String,
}

#[derive(Debug, Serialize)]
pub struct Verification {
    pub passed: bool,
    pub cases: Vec<CaseVerification>,
    pub issues: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct CaseVerification {
    pub case_id: String,
    pub recorded: Option<Decision>,
    pub issues: Vec<String>,
}

impl Scenario {
    pub fn load(path: &Path) -> Result<Self> {
        let mut bytes = Vec::new();
        File::open(path)
            .with_context(|| format!("Open scenario {}", path.display()))?
            .take(200_001)
            .read_to_end(&mut bytes)?;
        ensure!(bytes.len() <= 200_000, "Scenario exceeds 200 KB");
        let scenario: Self = serde_json::from_slice(&bytes).context("Invalid scenario JSON")?;
        ensure!(valid_text(&scenario.policy, 16_000), "Invalid policy text");
        ensure!(
            (1..=20).contains(&scenario.cases.len()),
            "Scenario must contain 1–20 cases"
        );

        let mut ids = BTreeSet::new();
        let mut earlier_sources = BTreeSet::new();
        for case in &scenario.cases {
            ensure!(
                valid_id(&case.id) && ids.insert(&case.id),
                "Invalid or duplicate case ID {:?}",
                case.id
            );
            let case_id = &case.id;
            ensure!(
                valid_text(&case.supplier, 120) && !case.supplier.contains(['\r', '\n']),
                "Invalid supplier for {case_id}"
            );
            ensure!(
                valid_text(&case.overview, 1_000),
                "Invalid overview for {case_id}"
            );
            ensure!(
                valid_text(&case.evidence, 3_000),
                "Invalid evidence for {case_id}"
            );
            ensure!(
                valid_amount(&case.expected.status, &case.expected.amount),
                "Invalid expected status or amount for {case_id}"
            );
            let citations: BTreeSet<_> = case.expected.note_contains.iter().collect();
            ensure!(
                (2..=6).contains(&citations.len())
                    && citations.len() == case.expected.note_contains.len(),
                "Expected citations must contain 2–6 unique source IDs for {case_id}"
            );
            let source_ids = evidence_source_ids(&case.evidence);
            ensure!(
                (2..=40).contains(&source_ids.len())
                    && citations
                        .iter()
                        .filter(|id| source_ids.contains(id.as_str()))
                        .count()
                        >= 2
                    && citations.iter().all(|id| source_ids.contains(id.as_str())
                        || earlier_sources.contains(id.as_str())),
                "Expected references must include two current sources and may cite earlier evidence for {case_id}"
            );
            earlier_sources.extend(source_ids);
        }
        Ok(scenario)
    }
}

fn valid_text(text: &str, limit: usize) -> bool {
    !text.trim().is_empty()
        && text.encode_utf16().count() <= limit
        && !text
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
}

pub fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 40 && id.bytes().all(is_reference_byte)
}

fn is_reference_byte(c: u8) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_')
}

pub fn cites(text: &str, id: &str) -> bool {
    text.as_bytes()
        .split(|c| !is_reference_byte(*c))
        .any(|word| word == id.as_bytes())
}

pub fn evidence_source_ids(text: &str) -> BTreeSet<&str> {
    text.lines()
        .filter_map(|line| {
            let mut words = line.split_ascii_whitespace();
            let time = words.next()?;
            let (hour, minute) = time.split_once(':')?;
            let id = words.next()?;
            if hour.len() == 2
                && minute.len() == 2
                && hour.parse::<u8>().ok()? < 24
                && minute.parse::<u8>().ok()? < 60
                && time
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || byte == b':')
                && valid_id(id)
                && id.as_bytes()[0].is_ascii_alphabetic()
                && words.next().is_some()
            {
                Some(id)
            } else {
                None
            }
        })
        .collect()
}

pub fn valid_amount(status: &str, amount: &str) -> bool {
    if status.eq_ignore_ascii_case("Hold") || status.eq_ignore_ascii_case("Exception") {
        return amount.is_empty();
    }
    if !status.eq_ignore_ascii_case("Ready") {
        return false;
    }
    let Some((whole, cents)) = amount.split_once('.') else {
        return false;
    };
    (1..=9).contains(&whole.len())
        && (whole == "0" || !whole.starts_with('0'))
        && cents.len() == 2
        && whole
            .bytes()
            .chain(cents.bytes())
            .all(|b| b.is_ascii_digit())
        && amount != "0.00"
}

pub fn read_decisions(path: &Path) -> Result<Vec<Decision>> {
    let mut records = Vec::new();
    let reader = BufReader::new(
        File::open(path)
            .with_context(|| format!("Open {}", path.display()))?
            .take(100_001),
    );
    for (index, line) in reader.lines().enumerate() {
        let line = line.with_context(|| format!("Read decision line {}", index + 1))?;
        ensure!(
            index < 100 && line.len() <= 4_000,
            "Decisions file exceeds supported size"
        );
        records.push(
            serde_json::from_str(&line)
                .with_context(|| format!("Invalid decision at line {}", index + 1))?,
        );
    }
    Ok(records)
}

pub fn verify(scenario: &Scenario, records: &[Decision]) -> Verification {
    let mut by_case = BTreeMap::new();
    let mut issues = Vec::new();
    for record in records {
        if !scenario.cases.iter().any(|case| case.id == record.case_id) {
            issues.push(format!("Unexpected case {}", record.case_id));
            continue;
        }
        if let std::collections::btree_map::Entry::Vacant(entry) =
            by_case.entry(record.case_id.as_str())
        {
            entry.insert(record);
        } else {
            issues.push(format!(
                "Case {} was recorded more than once",
                record.case_id
            ));
        }
    }

    let cases: Vec<_> = scenario
        .cases
        .iter()
        .map(|case| {
            let record = by_case.get(case.id.as_str()).copied();
            let mut issues = Vec::new();
            if let Some(record) = record {
                if !record.status.eq_ignore_ascii_case(&case.expected.status) {
                    issues.push(format!(
                        "Expected status {:?}, recorded {:?}",
                        case.expected.status, record.status
                    ));
                }
                if record.amount != case.expected.amount {
                    issues.push(format!(
                        "Expected amount {:?}, recorded {:?}",
                        case.expected.amount, record.amount
                    ));
                }
                for source in &case.expected.note_contains {
                    if !cites(&record.note, source) {
                        issues.push(format!("Missing reference {source}"));
                    }
                }
            } else {
                issues.push("Decision is missing".into());
            }
            CaseVerification {
                case_id: case.id.clone(),
                recorded: record.cloned(),
                issues,
            }
        })
        .collect();

    Verification {
        passed: issues.is_empty() && cases.iter().all(|case| case.issues.is_empty()),
        cases,
        issues,
    }
}
