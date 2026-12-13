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
            assert_eq!(r.method, "GET");
            let mut fresh = example(Family::LitterRobot5).data;
            fresh["state"]["lastSeen"] = json!(Utc::now());
            (200, fresh)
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

fn ready(family: Family) -> Robot {
    let mut robot = example(family);
    let field = if family == Family::LitterRobot5 {
        &mut robot.data["state"]
    } else {
        &mut robot.data
    };
    field["lastSeen"] = json!(Utc::now());
    robot
}

#[test]
fn cleaning_requires_known_consistent_fresh_sensor_data() {
    for family in [
        Family::LitterRobot3,
        Family::LitterRobot4,
        Family::LitterRobot5,
    ] {
        assert!(
            example(family).cleaning_blocker().is_some(),
            "stale {family:?}"
        );
        let robot = ready(family);
        assert_eq!(robot.cleaning_blocker(), None, "{family:?}");
        let mut invalid = robot.clone();
        let field = if family == Family::LitterRobot5 {
            &mut invalid.data["state"]
        } else {
            &mut invalid.data
        };
        field["lastSeen"] = json!(Utc::now() + Duration::hours(1));
        assert!(invalid.cleaning_blocker().is_some());
    }
    for (key, value) in [
        ("isOnline", json!("False")),
        ("isOnline", json!("FALSE")),
        ("isOnline", json!("unknown")),
        ("isOnline", json!(2)),
        ("catDetect", json!("Unknown")),
        ("pinchStatus", json!("Fault")),
        ("isBonnetRemoved", json!(true)),
        ("isDrawerFull", json!(true)),
        ("isDrawerRemoved", json!(true)),
        ("powerStatus", json!("Off")),
        ("displayCode", json!("DcCatDetect")),
        ("statusIndicator", json!({"type":"CAT_DETECTED"})),
        ("globeMotorFaultStatus", json!("FAULT_TIMEOUT")),
    ] {
        let mut robot = ready(Family::LitterRobot5);
        robot.data["state"][key] = value;
        assert!(robot.cleaning_blocker().is_some(), "{key}");
        assert_ne!(robot.status_text(), "Ready", "{key}");
    }
    for key in [
        "lastSeen",
        "catDetect",
        "pinchStatus",
        "isDrawerFull",
        "isBonnetRemoved",
        "isOnline",
    ] {
        let mut robot = ready(Family::LitterRobot5);
        robot.data["state"].as_object_mut().unwrap().remove(key);
        assert!(robot.cleaning_blocker().is_some(), "missing {key}");
    }
    let mut robot = ready(Family::LitterRobot4);
    robot.data["globeMotorFaultStatus"] = json!("FAULT_TIMEOUT");
    assert_eq!(robot.status_text(), "Motor Fault");
    assert!(robot.cleaning_blocker().is_some());
    let mut robot = ready(Family::LitterRobot3);
    robot.data["isDFITriggered"] = json!("unknown");
    assert!(robot.cleaning_blocker().is_some());
}

#[tokio::test]
async fn typed_and_dynamic_clean_commands_never_reuse_cached_readiness() {
    let (listener, session) = mock(Some(tokens(3600))).await;
    let server = tokio::spawn(async move {
        for family in [
            Family::LitterRobot3,
            Family::LitterRobot4,
            Family::LitterRobot5,
        ] {
            for _ in 0..2 {
                exchange(&listener, |r| {
                    let mut response = ready(family).data;
                    match family {
                        Family::LitterRobot3 => {
                            assert_eq!(r.method, "GET");
                            response["unitStatus"] = json!("CD");
                        }
                        Family::LitterRobot4 => {
                            assert!(r.json["query"].as_str().unwrap().starts_with("query "));
                            response
                                .as_object_mut()
                                .unwrap()
                                .remove("isCatDetectPending");
                            response = json!({"data":{"getLitterRobot4BySerial":response}});
                        }
                        Family::LitterRobot5 => {
                            assert_eq!(r.method, "GET");
                            response["state"]["powerStatus"] = json!("Off");
                        }
                        _ => unreachable!(),
                    }
                    (200, response)
                })
                .await;
            }
        }
    });
    for family in [
        Family::LitterRobot3,
        Family::LitterRobot4,
        Family::LitterRobot5,
    ] {
        assert!(matches!(
            ready(family).start_cleaning(&session).await,
            Err(Error::Invalid(_))
        ));
        assert!(matches!(
            ready(family)
                .execute(&session, "start_cleaning", &json!({}))
                .await,
            Err(Error::Invalid(_))
        ));
    }
    server.await.unwrap();
}

#[test]
fn camera_and_privacy_status_do_not_assert_unreported_values() {
    let mut robot = Robot::new(Family::LitterRobot5, json!({"serial":"robot"})).unwrap();
    assert!(robot.status()["camera_audio_enabled"].is_null());
    assert!(robot.status()["privacy_mode"].is_null());
    robot.data["cameraAudioEnabled"] = json!(false);
    robot.data["cameraAudioVerifiedAt"] = json!(Utc::now());
    robot
        .update(json!({"soundSettings":{"cameraAudioEnabled":true}}))
        .unwrap();
    assert!(robot.status()["camera_audio_enabled"].is_null());
    assert!(robot.status()["camera_audio_verified_at"].is_string());
    robot.data["cameraAudioEnabled"] = Value::Null;
    robot
        .update(json!({"soundSettings":{"cameraAudioEnabled":false}}))
        .unwrap();
    assert!(robot.status()["camera_audio_enabled"].is_null());
}

#[tokio::test]
async fn lr5_firmware_does_not_claim_a_comparison() {
    let mut robot = example(Family::LitterRobot5);
    let session = Session::new(None).unwrap();
    assert!(matches!(
        robot.has_firmware_update(&session, true).await,
        Err(Error::Unsupported(_))
    ));
    assert!(matches!(
        robot.get_latest_firmware(&session, true).await,
        Err(Error::Unsupported(_))
    ));
    let details = robot.get_firmware_details(&session, false).await.unwrap();
    assert!(details.get("latestFirmware").is_none());
    assert_eq!(details["currentFirmware"]["espFirmwareVersion"], "v2.5.6");
    assert!(details["updateAvailable"].is_null());
}

#[test]
fn lr3_wall_clock_round_trips_and_rejects_dst_gaps_and_folds() {
    let mut lr3 = example(Family::LitterRobot3);
    let when = |s: &str| s.parse::<DateTime<Utc>>().unwrap();
    let winter = when("2026-12-14T02:00:00Z");
    assert!(lr3.lr3_sleep_timestamp(Some(1350), winter).is_err());
    lr3.set_lr3_timezone(chrono_tz::America::Toronto);
    for (now, expected) in [
        (winter, "2026-12-14T03:30:00Z"),
        (when("2026-07-10T12:00:00Z"), "2026-07-11T02:30:00Z"),
    ] {
        let stamp = lr3.lr3_sleep_timestamp(Some(1350), now).unwrap();
        assert_eq!(stamp, when(expected).timestamp());
        lr3.data["sleepModeTime"] = json!(stamp);
        let day = &lr3.sleep_schedule().unwrap().days[0];
        assert_eq!(day.sleep_time.to_string(), "22:30:00");
        assert_eq!(day.wake_time.to_string(), "06:30:00");
    }
    assert!(
        lr3.lr3_sleep_timestamp(Some(150), when("2026-03-08T12:00:00Z"))
            .is_err()
    );
    assert!(
        lr3.lr3_sleep_timestamp(Some(90), when("2026-11-01T12:00:00Z"))
            .is_err()
    );
}

#[tokio::test]
async fn lr4_sync_copies_all_days_and_verifies_cloud_readback() {
    let source = example(Family::LitterRobot4);
    let mut target = source.clone();
    target.data["serial"] = json!("target");
    target.data["weekdaySleepModeEnabled"]["Saturday"]["isEnabled"] = json!(true);
    target.data["weekdaySleepModeEnabled"]["Monday"]["wakeTime"] = json!(700);
    let (listener, session) = mock(Some(tokens(3600))).await;
    let server = tokio::spawn(async move {
        exchange(&listener, |r| {
            let vars = &r.json["variables"];
            assert_eq!(vars["serial"], "target");
            assert_eq!(vars["command"], "setSleepWakeTimes");
            let sent: Value = serde_json::from_str(vars["value"].as_str().unwrap()).unwrap();
            assert_eq!(sent["days"].as_array().unwrap().len(), 7);
            assert_eq!(
                sent["days"][0],
                json!({"sleepMinutes":0,"wakeMinutes":510,"enabled":true})
            );
            assert_eq!(
                sent["days"][1],
                json!({"sleepMinutes":1410,"wakeMinutes":450,"enabled":true})
            );
            assert_eq!(
                sent["days"][6],
                json!({"sleepMinutes":1380,"wakeMinutes":510,"enabled":false})
            );
            (200, json!({"data":{"sendLitterRobot4Command":"sent"}}))
        })
        .await;
        exchange(&listener, |r| {
            assert_eq!(r.json["variables"]["serial"], "target");
            let mut target = example(Family::LitterRobot4).data;
            target["serial"] = json!("target");
            (200, json!({"data":{"getLitterRobot4BySerial":target}}))
        })
        .await;
    });
    assert!(target.copy_sleep_schedule(&session, &source).await.unwrap());
    assert_eq!(target.sleep_schedule(), source.sleep_schedule());
    server.await.unwrap();
}

#[tokio::test]
async fn lr5_missing_day_inserted_and_mismatched_readback_is_an_error() {
    let mut robot = example(Family::LitterRobot5);
    robot.data["sleepSchedules"] =
        json!([{"dayOfWeek":3,"isEnabled":false,"sleepTime":0,"wakeTime":0,"syncVersion":2}]);
    let before = robot.data.clone();
    let (listener, session) = mock(Some(tokens(3600))).await;
    let server = tokio::spawn(async move {
        exchange(&listener, |r| {
            assert_eq!(r.method, "PATCH");
            assert_eq!(r.json["sleepSchedules"][0]["syncVersion"], 2);
            assert_eq!(
                r.json["sleepSchedules"][1],
                json!({"dayOfWeek":2,"isEnabled":true,"sleepTime":1215,"wakeTime":360})
            );
            (200, Value::Null)
        })
        .await;
        exchange(&listener, |r| {
            assert_eq!(r.method, "GET");
            (200, before)
        })
        .await;
    });
    let result = robot
        .execute(
            &session,
            "set_sleep_mode",
            &json!({"enabled":true,"start_time":"20:15","wake_time":"06:00","day_of_week":2}),
        )
        .await;
    assert!(matches!(result, Err(Error::Protocol(_))));
    assert_eq!(robot.sleep_schedule().unwrap().days.len(), 1);
    server.await.unwrap();
}

#[test]
fn updates_cannot_switch_target_or_mix_another_devices_sensors() {
    let mut lr3 = example(Family::LitterRobot3);
    let original = lr3.id();
    assert!(lr3.update(json!({"litterRobotId":"different"})).is_err());
    assert_eq!(lr3.id(), original);
    let mut lr5 = ready(Family::LitterRobot5);
    let before = lr5.data.clone();
    assert!(
        lr5.update(json!({"state":{"serial":"different","isOnline":true}}))
            .is_err()
    );
    assert_eq!(lr5.data, before);
}

#[test]
fn visit_history_only_exposes_identifiers_for_visits() {
    let rows = json!([
        {"timestamp":"2025-01-01T00:00:00Z","type":"PET_VISIT","eventId":"visit","petId":"cat","cameraEventId":"private"},
        {"timestamp":"2025-01-01T01:00:00Z","type":"PET_VISIT","eventId":"visit2","petVisit":{"petId":"cat2"}},
        {"timestamp":"2025-01-01T02:00:00Z","type":"OFFLINE","eventId":"other","petId":"other"}
    ]);
    let result = api::activities(&rows, |v| display(&v["type"])).unwrap();
    assert_eq!(result[0]["event_id"], "visit");
    assert_eq!(result[0]["pet_id"], "cat");
    assert!(result[0].get("cameraEventId").is_none());
    assert_eq!(result[1]["pet_id"], "cat2");
    assert!(result[2].get("event_id").is_none());
    assert!(result[2].get("pet_id").is_none());
    assert!(api::activities(&json!([{"timestamp":"invalid"}]), |_| "x".into()).is_err());
}

#[tokio::test]
async fn lr4_command_acknowledgements_reject_unexpected_or_sensitive_messages() {
    let (listener, session) = mock(Some(tokens(3600))).await;
    let server = tokio::spawn(async move {
        for message in [
            "Error: private",
            "private",
            "command \"setClumpTime (0x02160007)\" sent",
        ] {
            exchange(&listener, |_| {
                (200, json!({"data":{"sendLitterRobot4Command":message}}))
            })
            .await;
        }
    });
    let mut lr4 = example(Family::LitterRobot4);
    for _ in 0..2 {
        let err = lr4.set_wait_time(&session, 7).await.unwrap_err();
        assert!(!err.to_string().contains("private"));
    }
    assert!(lr4.set_wait_time(&session, 7).await.unwrap());
    server.await.unwrap();
}
