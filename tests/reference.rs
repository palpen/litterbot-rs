//! Expected values captured from the pinned Python models and their MCP formatter.
use litterbot::{Family, Robot};
use serde::Deserialize;
use serde_json::Value;

#[derive(Deserialize)]
struct Case {
    family: Family,
    input: Value,
    expected: Value,
}

#[test]
fn public_status_matches_upstream_snapshots() {
    let cases: Vec<Case> =
        serde_json::from_str(include_str!("fixtures/robot_snapshots.json")).unwrap();
    let mut mismatches = Vec::new();
    for case in cases {
        let robot = Robot::new(case.family, case.input).unwrap();
        let actual = robot.status();
        for (field, expected) in case.expected.as_object().unwrap() {
            if &actual[field] != expected {
                mismatches.push(format!(
                    "{} {field}: got {} expected {expected}",
                    robot.serial(),
                    actual[field]
                ));
            }
        }
    }
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
}
