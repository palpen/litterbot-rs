//! Exercise account entry points against a loopback cloud API.
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use chrono::Utc;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::collections::HashMap;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
};
use tokio_tungstenite::{accept_async, tungstenite::Message};

use crate::{API_KEY, Account, Family, Robot, Session, Tokens};

pub(crate) struct Request {
    pub(crate) method: String,
    pub(crate) path: String,
    pub(crate) headers: HashMap<String, String>,
    pub(crate) json: Value,
}

pub(crate) async fn exchange(listener: &TcpListener, check: impl FnOnce(Request) -> (u16, Value)) {
    let (mut socket, _) = listener.accept().await.unwrap();
    let mut input = BufReader::new(&mut socket);
    let mut line = String::new();
    input.read_line(&mut line).await.unwrap();
    let method = line.split_whitespace().next().unwrap().to_owned();
    let path = line.split_whitespace().nth(1).unwrap().to_string();
    let mut headers = HashMap::new();
    loop {
        line.clear();
        input.read_line(&mut line).await.unwrap();
        if line.trim().is_empty() {
            break;
        }
        let (name, value) = line.split_once(':').unwrap();
        headers.insert(name.to_lowercase(), value.trim().to_string());
    }
    let mut bytes = vec![
        0;
        headers
            .get("content-length")
            .and_then(|l| l.parse().ok())
            .unwrap_or(0)
    ];
    input.read_exact(&mut bytes).await.unwrap();
    let json = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap()
    };
    let (status, body) = check(Request {
        method,
        path,
        headers,
        json,
    });
    let body = body.to_string();
    socket.write_all(format!("HTTP/1.1 {status} Test\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
}

fn jwt(delta: i64) -> String {
    let p = json!({"mid":"user","exp":Utc::now().timestamp()+delta});
    format!("e30.{}.test", URL_SAFE_NO_PAD.encode(p.to_string()))
}
pub(crate) fn tokens(delta: i64) -> Tokens {
    Tokens {
        access_token: "access".into(),
        id_token: jwt(delta),
        refresh_token: Some("refresh".into()),
    }
}
pub(crate) async fn mock(tokens: Option<Tokens>) -> (TcpListener, Session) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut session = Session::new(tokens).unwrap();
    session.test_origin = Some(
        format!("http://{}/", listener.local_addr().unwrap())
            .parse()
            .unwrap(),
    );
    (listener, session)
}

#[tokio::test]
async fn srp_login_and_token_notifications() {
    let (listener, session) = mock(None).await;
    let mut changes = session.subscribe_tokens();
    let server = tokio::spawn(async move {
        exchange(&listener,|r| {
            assert!(r.headers["x-amz-target"].ends_with(".InitiateAuth"));
            assert_eq!(r.json["AuthFlow"],"USER_SRP_AUTH");
            assert_eq!(r.json["AuthParameters"]["USERNAME"],"test@example.com");
            assert!(!r.json["AuthParameters"]["SRP_A"].as_str().unwrap().is_empty());
            (200,json!({"ChallengeName":"PASSWORD_VERIFIER","Session":"challenge",
                "ChallengeParameters":{"USER_ID_FOR_SRP":"internal-user","SALT":"af","SRP_B":"04","SECRET_BLOCK":"YmxvY2s="}}))
        }).await;
        exchange(&listener,|r| {
            assert!(r.headers["x-amz-target"].ends_with(".RespondToAuthChallenge"));
            assert_eq!(r.json["ChallengeResponses"]["USERNAME"],"internal-user");
            let signature=r.json["ChallengeResponses"]["PASSWORD_CLAIM_SIGNATURE"].as_str().unwrap();
            assert_eq!(STANDARD.decode(signature).unwrap().len(),32);
            assert_eq!(r.json["Session"],"challenge");
            (200,json!({"AuthenticationResult":{"IdToken":jwt(3600),"AccessToken":"a","RefreshToken":"r"}}))
        }).await;
    });
    session.login("test@example.com", "example").await.unwrap();
    changes.changed().await.unwrap();
    assert_eq!(
        changes.borrow().as_ref().unwrap().refresh_token.as_deref(),
        Some("r")
    );
    assert_eq!(session.user_id().unwrap(), "user");
    server.await.unwrap();
}

#[tokio::test]
async fn concurrent_expired_requests_share_one_token_refresh() {
    let (listener, session) = mock(Some(tokens(-60))).await;
    let expected = jwt(3600);
    let token = expected.clone();
    let server = tokio::spawn(async move {
        exchange(&listener, |r| {
            assert_eq!(r.json["AuthFlow"], "REFRESH_TOKEN_AUTH");
            assert_eq!(r.json["AuthParameters"]["REFRESH_TOKEN"], "refresh");
            (
                200,
                json!({"AuthenticationResult":{"IdToken":token,"AccessToken":"new"}}),
            )
        })
        .await;
    });
    let (a, b) = tokio::join!(session.id_token(), session.id_token());
    assert_eq!((a.unwrap(), b.unwrap()), (expected.clone(), expected));
    assert_eq!(
        session.tokens().unwrap().refresh_token.as_deref(),
        Some("refresh")
    );
    server.await.unwrap();
}

#[tokio::test]
async fn discovery_refresh_pets_and_partial_service_outage() {
    let (listener, session) = mock(Some(tokens(3600))).await;
    let server = tokio::spawn(async move {
        for _ in 0..4 {
            exchange(&listener,|r| {
                assert!(r.headers["authorization"].starts_with("Bearer "));
                (200,match r.path.as_str(){
                    "/users/user/robots"=>{
                        assert_eq!(r.headers["x-api-key"],API_KEY);
                        json!([{"litterRobotId":"3","litterRobotSerial":"S3"},{"litterRobotId":"gone","litterRobotSerial":null}])
                    }
                    "/robots"=>json!([{"serial":"S5","type":"LR5"}]),
                    "/graphql"=>json!({"data":{"getLitterRobot4ByUser":[{"serial":"S4","unitId":"4"}]}}),
                    "/v1/graphql"=>json!({"data":{"feeder_unit":[{"serial":"SF","id":7}]}}),
                    _=>panic!("unexpected {}",r.path),
                })
            }).await;
        }
        exchange(&listener, |r| {
            assert_eq!(r.path, "/graphql/");
            assert_eq!(r.json["variables"]["userId"], "user");
            (
                200,
                json!({"data":{"getPetsByUser":[{"petId":"p","name":"Cat"}]}}),
            )
        })
        .await;
        exchange(&listener,|r| {
            assert_eq!(r.json["variables"],json!({"petId":"p","limit":3}));
            (200,json!({"data":{"getWeightHistoryByPetId":[{"timestamp":"2026-01-01T00:00:00Z","weight":9.1}]}}))
        }).await;
        for _ in 0..2 {
            exchange(&listener, |r| {
                if r.path == "/robots" {
                    (503, Value::Null)
                } else {
                    (200, json!([]))
                }
            })
            .await;
        }
        exchange(&listener, |r| {
            assert_eq!(r.path, "/robots/S5");
            (200, json!({"name":"Updated name"}))
        })
        .await;
    });
    let mut account = Account::new(session);
    account.load_robots().await.unwrap();
    assert_eq!(account.robots.len(), 4);
    account.load_pets().await.unwrap();
    assert_eq!(account.get_pet("p").unwrap().name(), "Cat");
    assert_eq!(
        account.pets[0]
            .fetch_weight_history(&account.session, 3)
            .await
            .unwrap()[0]
            .weight,
        9.1
    );
    account
        .load_families(&[Family::LitterRobot3, Family::LitterRobot5])
        .await
        .unwrap();
    assert_eq!(account.robots.len(), 1);
    assert_eq!(account.robots[0].serial(), "S5");
    assert_eq!(account.discovery_errors[0].0, Family::LitterRobot5);
    account.refresh_robots().await.unwrap();
    assert_eq!(account.get_robot("S5").unwrap().name(), "Updated name");
    server.await.unwrap();
}

#[tokio::test]
async fn account_applies_live_updates_and_stops_subscriptions() {
    let (listener, session) = mock(Some(tokens(3600))).await;
    let server = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let mut ws = accept_async(socket).await.unwrap();
        let ping = ws.next().await.unwrap().unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(ping.to_text().unwrap()).unwrap(),
            json!({"action":"ping"})
        );
        ws.send(Message::text(json!({"name":"LitterRobot","type":"MODIFY","data":{"litterRobotId":"LR","unitStatus":"CCC"}}).to_string())).await.unwrap();
        ws.next().await;
    });
    let mut account = Account::new(session);
    account.robots.push(
        Robot::new(
            Family::LitterRobot3,
            json!({"litterRobotId":"LR","litterRobotSerial":"S","unitStatus":"RDY"}),
        )
        .unwrap(),
    );
    let mut sub = account.subscribe();
    let update = tokio::time::timeout(std::time::Duration::from_secs(3), sub.recv())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let robot = account.apply_update(update).unwrap().unwrap();
    assert_eq!(robot.data["unitStatus"], "CCC");
    assert_eq!(robot.serial(), "S");
    sub.close().await;
    server.await.unwrap();
}

#[tokio::test]
async fn lr5_poll_applies_only_returned_fields() {
    let (listener, session) = mock(Some(tokens(3600))).await;
    let server = tokio::spawn(async move {
        exchange(&listener, |r| {
            assert_eq!(r.path, "/robots/S5");
            (200, json!({"state":{"isOnline":true}}))
        })
        .await;
    });
    let mut account = Account::new(session);
    account.robots.push(
        Robot::new(
            Family::LitterRobot5,
            json!({"serial":"S5","name":"Original"}),
        )
        .unwrap(),
    );
    let mut sub = account.subscribe();
    // A local mutation may complete while the poll is in flight.
    account.robots[0].update(json!({"name":"Renamed"})).unwrap();
    let event = tokio::time::timeout(std::time::Duration::from_secs(3), sub.recv())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    account.apply_update(event).unwrap();
    assert_eq!(account.robots[0].name(), "Renamed");
    assert_eq!(account.robots[0].data["state"]["isOnline"], true);
    sub.close().await;
    server.await.unwrap();
}

#[tokio::test]
async fn graphql_subscriptions_authenticate_and_route_multiple_devices() {
    use tokio_tungstenite::tungstenite::handshake::server::{Request as Upgrade, Response};
    for family in [Family::LitterRobot4, Family::FeederRobot] {
        let (listener, session) = mock(Some(tokens(3600))).await;
        let mut account = Account::new(session);
        for i in 1..=2 {
            let row = json!({"serial":format!("S{i}"),"id":i,"unitId":format!("U{i}")});
            account.robots.push(Robot::new(family, row).unwrap());
        }
        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_hdr_async(
                socket,
                move |req: &Upgrade, mut resp: Response| {
                    if family == Family::LitterRobot4 {
                        let params: HashMap<_, _> =
                            url::form_urlencoded::parse(req.uri().query().unwrap().as_bytes())
                                .into_owned()
                                .collect();
                        let auth: Value =
                            serde_json::from_slice(&STANDARD.decode(&params["header"]).unwrap())
                                .unwrap();
                        assert_eq!(auth["host"], "lr4.iothings.site");
                        assert!(
                            auth["Authorization"]
                                .as_str()
                                .unwrap()
                                .starts_with("Bearer ")
                        );
                    }
                    let protocol = &req.headers()["sec-websocket-protocol"];
                    resp.headers_mut()
                        .insert("sec-websocket-protocol", protocol.clone());
                    Ok(resp)
                },
            )
            .await
            .unwrap();
            let mut frames = Vec::new();
            for _ in 0..if family == Family::LitterRobot4 { 1 } else { 3 } {
                let msg = ws.next().await.unwrap().unwrap();
                frames.push(serde_json::from_str::<Value>(msg.to_text().unwrap()).unwrap());
            }
            let update = if family == Family::LitterRobot4 {
                let query: Value =
                    serde_json::from_str(frames[0]["payload"]["data"].as_str().unwrap()).unwrap();
                assert_eq!(query["variables"]["userId"], "user");
                json!({"litterRobot4StateSubscriptionByUser":{"robots":[{"unitId":"U2","name":"Second"}]}})
            } else {
                assert_eq!(frames[0]["type"], "connection_init");
                assert_eq!(frames[1]["payload"]["variables"]["id"], 1);
                assert_eq!(frames[2]["payload"]["variables"]["id"], 2);
                json!({"feeder_unit_by_pk":{"id":2,"name":"Second"}})
            };
            ws.send(Message::text(
                json!({"type":"data","payload":{"data":update}}).to_string(),
            ))
            .await
            .unwrap();
            ws.next().await;
        });
        let mut sub = account.subscribe();
        let update = tokio::time::timeout(std::time::Duration::from_secs(3), sub.recv())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(
            account.apply_update(update).unwrap().unwrap().serial(),
            "S2"
        );
        assert_eq!(account.robots[1].name(), "Second");
        sub.close().await;
        server.await.unwrap();
    }
}
