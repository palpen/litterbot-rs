//! Sample states and status cases in tests/fixtures/robots are from pylitterbot.
use super::*;
use crate::account_tests::{exchange, mock, tokens};
use chrono::TimeZone;

fn example(family: Family) -> Robot {
    let cases: Vec<Value> =
        serde_json::from_str(include_str!("../../tests/fixtures/robot_snapshots.json")).unwrap();
    let family_key = serde_json::to_value(family).unwrap();
    let case = cases
        .into_iter()
        .find(|c| c["family"] == family_key)
        .unwrap();
    Robot::new(family, case["input"].clone()).unwrap()
}
#[test]
fn lr3_drawer_estimates_follow_updates() {
    let mut robot = example(Family::LitterRobot3);
    assert_eq!(robot.waste_drawer_level(), 50.0);
    assert_eq!(robot.status_text(), "Ready");
    assert_eq!(robot.status()["night_light_mode_enabled"], true);
    robot
        .update(json!({"unitStatus":"DF2","cycleCount":"28"}))
        .unwrap();
    assert_eq!(robot.cycle_capacity(), 29);
    robot
        .update(json!({"unitStatus":"CCP","cycleCount":"29"}))
        .unwrap();
    assert!(robot.is_waste_drawer_full());
    assert_eq!(robot.waste_drawer_level(), 96.7);
    robot
        .update(json!({"unitStatus":"RDY","cycleCount":0}))
        .unwrap();
    assert_eq!(robot.waste_drawer_level(), 0.0);
    assert!(!robot.is_waste_drawer_full());
    assert!(
        robot
            .update(json!({"litterRobotSerial":"another","unitStatus":"OFF"}))
            .is_err()
    );
    assert_eq!(robot.status_text(), "Ready");
}

#[test]
fn all_upstream_lr4_and_lr5_status_cases() {
    for (family, cases) in [
        (
            Family::LitterRobot4,
            include_str!("../../tests/fixtures/robots/lr4-states.json"),
        ),
        (
            Family::LitterRobot5,
            include_str!("../../tests/fixtures/robots/lr5-states.json"),
        ),
    ] {
        let cases: Vec<(Value, String)> = serde_json::from_str(cases).unwrap();
        for (patch, expected) in cases {
            let mut r = example(family);
            r.update(patch.clone()).unwrap();
            assert_eq!(r.status_text(), expected, "{family:?}: {patch}");
        }
    }
}

#[test]
fn current_and_legacy_telemetry() {
    let r = example(Family::LitterRobot4);
    let state = r.status();
    assert_eq!(state["litter_level"], 40.0);
    assert_eq!(state["litter_level_calculated"], 40.0);
    assert_eq!(state["panel_brightness"], "HIGH");
    assert_eq!(state["globe_motor_fault_status"], "FAULT_CLEAR");
    let mut r = example(Family::LitterRobot5);
    let state = r.status();
    assert_eq!(state["pet_weight"], 11.04);
    assert_eq!(state["globe_motor_fault_status"], "FAULT_CLEAR");
    assert_eq!(
        r.firmware().as_deref(),
        Some("ESP: v2.5.6 / MCU: v5.7.4 2904_106")
    );
    r.data["state"]["hopperStatusIndicator"] = json!({"value":"DISABLED","title":"Disabled"});
    r.data["state"]["isHopperInstalled"] = json!(true);
    assert_eq!(r.status()["is_hopper_removed"], true);
}

#[test]
fn sleep_windows_use_robot_timezone_and_full_day_semantics() {
    let r = example(Family::LitterRobot4);
    let tz = chrono_tz::America::Denver;
    let now = tz.with_ymd_and_hms(2022, 7, 21, 12, 0, 0).unwrap();
    let (s, e) = r.sleep_schedule().unwrap().window(now).unwrap();
    assert_eq!(s, tz.with_ymd_and_hms(2022, 7, 21, 23, 30, 0).unwrap());
    assert_eq!(e, tz.with_ymd_and_hms(2022, 7, 21, 7, 30, 0).unwrap());
    for (family, mut fixture, key, expected) in [
        (
            Family::LitterRobot4,
            example(Family::LitterRobot4).data,
            "weekdaySleepModeEnabled",
            true,
        ),
        (
            Family::LitterRobot5,
            example(Family::LitterRobot5).data,
            "sleepSchedules",
            false,
        ),
    ] {
        let base = Robot::new(family, fixture.clone()).unwrap();
        fixture[key] = schedule::schedule_update(
            &base,
            &json!({"enabled":true,"start_time":"00:00","wake_time":"00:00"}),
        )
        .unwrap();
        assert_eq!(
            Robot::new(family, fixture)
                .unwrap()
                .sleep_schedule()
                .unwrap()
                .active(now),
            expected
        );
    }
}

#[tokio::test]
async fn commands_use_each_family_wire_format_and_validate_before_sending() {
    let (listener, session) = mock(Some(tokens(3600))).await;
    let server = tokio::spawn(async move {
        exchange(&listener, |r| {
            assert_eq!(r.method, "POST");
            assert!(r.path.ends_with("/dispatch-commands"));
            assert_eq!(r.json, json!({"command":"<WF"}));
            (200, json!({}))
        })
        .await;
        exchange(&listener, |r| {
            assert_eq!(r.method, "POST");
            assert_eq!(r.path, "/graphql");
            assert!(
                r.json["query"]
                    .as_str()
                    .unwrap()
                    .contains("sendLitterRobot4Command")
            );
            assert_eq!(r.json["variables"]["command"], "setClumpTime");
            assert_eq!(
                serde_json::from_str::<Value>(r.json["variables"]["value"].as_str().unwrap())
                    .unwrap(),
                json!({"clumpTime":25})
            );
            (200, json!({"data":{"sendLitterRobot4Command":"sent"}}))
        })
        .await;
        exchange(&listener, |r| {
            assert_eq!(r.method, "PATCH");
            assert!(r.path.ends_with("000001"));
            assert_eq!(r.json, json!({"litterRobotSettings":{"cycleDelay":30}}));
            (200, json!({}))
        })
        .await;
        exchange(&listener, |r| {
            assert_eq!(r.method, "POST");
            assert!(r.path.ends_with("/commands"));
            assert_eq!(r.json, json!({"type":"CLEAN_CYCLE"}));
            (200, json!({}))
        })
        .await;
    });
    let mut lr3 = example(Family::LitterRobot3);
    assert!(lr3.set_wait_time(&session, 25).await.is_err());
    assert!(lr3.set_wait_time(&session, 15).await.unwrap());
    assert!(
        example(Family::LitterRobot4)
            .set_wait_time(&session, 25)
            .await
            .unwrap()
    );
    let mut lr5 = example(Family::LitterRobot5);
    lr5.data["litterRobotSettings"]["isSmartWeightEnabled"] = json!(true);
    assert!(lr5.set_wait_time(&session, 30).await.unwrap());
    assert_eq!(lr5.wait_minutes(), 30);
    assert_eq!(
        lr5.data["litterRobotSettings"]["isSmartWeightEnabled"],
        true
    );
    assert!(lr5.start_cleaning(&session).await.unwrap());
    server.await.unwrap();
}

#[tokio::test]
async fn rejected_settings_preserve_snapshot() {
    let (listener, session) = mock(Some(tokens(3600))).await;
    let server = tokio::spawn(async move {
        exchange(&listener, |_| (400, json!({"message":"rejected"}))).await;
    });
    let mut r = example(Family::LitterRobot5);
    let before = r.data.clone();
    assert!(r.set_name(&session, "new name").await.is_err());
    assert_eq!(r.data, before);
    server.await.unwrap();
}

#[tokio::test]
async fn activity_and_insight_responses_decode_into_domain_types() {
    let (listener, session) = mock(Some(tokens(3600))).await;
    let server = tokio::spawn(async move {
        exchange(&listener,|r|{
            assert_eq!(r.json["variables"]["startTimestamp"],"2025-01-01 00:00:01");
            (200,json!({"data":{"getLitterRobot4Activity":[
                {"value":"catWeight","timestamp":"2025-01-02T00:00:00.125Z","actionValue":"8.3"},
                {"value":"robotCycleStatusIdle","timestamp":"2025-01-02T00:01:00Z"}
            ]}}))
        }).await;
        exchange(&listener, |r| {
            assert!(r.path.ends_with("activity?limit=2"));
            (
                200,
                json!({"activities":[{"unitStatus":"CCP","timestamp":"2025-01-02T01:00:00"}]}),
            )
        })
        .await;
        exchange(&listener,|r|{
            assert!(r.path.ends_with("insights?days=7&timezoneOffset=-300"));
            (200,json!({"totalCycles":4,"averageCycles":0.57,"cycleHistory":[{"date":"2025-01-02","cyclesCompleted":2}]}))
        }).await;
    });
    let mut lr4 = example(Family::LitterRobot4);
    let history = lr4
        .execute(
            &session,
            "get_activity_history",
            &json!({"start":"2025-01-01T01:00:00.1+01:00"}),
        )
        .await
        .unwrap();
    assert_eq!(history[0]["action"], "Pet Weight Recorded: 8.3 lbs");
    assert_eq!(history[1]["action"], "Clean Cycle Complete");
    let mut lr3 = example(Family::LitterRobot3);
    let history = lr3.get_activity_history(&session, 2).await.unwrap();
    assert_eq!(history[0].action, "Clean Cycle In Progress");
    assert_eq!(
        history[0].timestamp,
        Utc.with_ymd_and_hms(2025, 1, 2, 1, 0, 0).unwrap()
    );
    let insights = lr3.get_insight(&session, 7, Some(-300)).await.unwrap();
    assert_eq!(insights.total_cycles, 4);
    assert_eq!(insights.cycle_history[0].cycles, 2);
    server.await.unwrap();
}

#[test]
fn sparse_lr5_sleep_updates_preserve_unrelated_days_and_metadata() {
    let initial = json!([
        {"dayOfWeek":4,"sleepTime":998,"wakeTime":188,"isEnabled":true,"syncVersion":2},
        {"dayOfWeek":0,"sleepTime":0,"wakeTime":0,"isEnabled":false}
    ]);
    let robot = Robot::new(
        Family::LitterRobot5,
        json!({"serial":"lr5","sleepSchedules":initial}),
    )
    .unwrap();
    let updated = schedule::schedule_update(
        &robot,
        &json!({"enabled":true,"day_of_week":0,"start_time":"23:30","wake_time":1440}),
    )
    .unwrap();
    assert_eq!(updated[0], initial[0]);
    assert_eq!(
        updated[1],
        json!({"dayOfWeek":0,"sleepTime":1410,"wakeTime":1440,"isEnabled":true})
    );
    assert_eq!(updated.as_array().unwrap().len(), 2);
}
